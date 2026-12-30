//! One VM invocation owns the counters, even before lazy adapter selection.
//! A failed admission poisons this invocation so fallback paths cannot hide it.
use super::{Gpu, RESIDENT_LIMIT};
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exhausted {
    Resident,
    Dispatches,
}

#[derive(Default)]
pub struct Budget {
    bytes: Option<u64>,
    dispatch_limit: Option<u64>,
    used: Cell<u64>,
    peak: Cell<u64>,
    failure: Cell<Option<Exhausted>>,
}

impl Budget {
    pub fn new(bytes: Option<u64>, dispatch_limit: Option<u64>) -> Self {
        Self {
            bytes,
            dispatch_limit,
            ..Self::default()
        }
    }

    pub fn enabled(&self) -> bool {
        self.bytes.is_some() || self.dispatch_limit.is_some()
    }

    pub fn restore(&self, used: u64, peak: u64) {
        self.used.set(used);
        self.peak.set(peak);
        self.failure.set(None);
    }

    pub fn usage(&self) -> (u64, u64) {
        (self.used.get(), self.peak.get())
    }

    pub fn failure(&self) -> Option<Exhausted> {
        self.failure.get()
    }

    fn check(&self) -> Result<(), String> {
        match self.failure() {
            Some(Exhausted::Resident) => Err("max_gpu_resident_bytes exceeded".into()),
            Some(Exhausted::Dispatches) => Err("max_gpu_dispatches exhausted".into()),
            None => Ok(()),
        }
    }

    fn admit(&self, live: u64, extra: u64) -> Result<(), String> {
        self.check()?;
        if let Some(limit) = self.bytes {
            if live.checked_add(extra).is_none_or(|n| n > limit) {
                self.failure.set(Some(Exhausted::Resident));
                return self.check();
            }
        }
        Ok(())
    }

    fn dispatch(&self) -> bool {
        if self.failure().is_some() {
            return false;
        }
        let used = self.used.get();
        if self.dispatch_limit.is_some_and(|limit| used >= limit) {
            self.failure.set(Some(Exhausted::Dispatches));
            return false;
        }
        self.used.set(used.saturating_add(1));
        true
    }
}

impl Gpu {
    pub fn for_budget(budget: &Rc<Budget>) -> Result<Rc<Self>, String> {
        if !budget.enabled() {
            return Self::for_request();
        }
        // Never inherit a resident worker's retained graphs or queued uploads.
        let mut gpu = Self::new()?;
        let device = Rc::get_mut(&mut gpu).expect("fresh adapter");
        device.budget = Some(budget.clone());
        if budget.bytes.is_some() {
            device.cache_budget = 0;
        }
        Ok(gpu)
    }

    pub fn resident_limit(&self) -> u64 {
        self.budget
            .as_ref()
            .and_then(|b| b.bytes)
            .unwrap_or(RESIDENT_LIMIT)
            .min(RESIDENT_LIMIT)
    }

    pub(super) fn check_storage(&self, extra: u64) -> Result<(), String> {
        if let Some(b) = &self.budget {
            b.admit(self.resident_bytes(), extra)?;
        }
        Ok(())
    }

    pub(super) fn admit_dispatch(&self) -> bool {
        self.budget.as_ref().is_none_or(|b| b.dispatch())
    }

    // A partially encoded command buffer must never reach the queue.
    pub(super) fn check_submission(&self) -> Result<(), String> {
        if let Some(b) = &self.budget {
            b.check()?;
        }
        Ok(())
    }

    pub(super) fn observe_resident(&self, bytes: u64) {
        if let Some(b) = &self.budget {
            b.peak.set(b.peak.get().max(bytes));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_admission_release_overflow_and_reset() {
        let b = Budget::new(Some(16), Some(2));
        b.admit(8, 8).unwrap();
        b.admit(0, 16).unwrap();
        assert!(b.admit(16, 1).is_err());
        assert!(!b.dispatch());
        assert_eq!(b.failure(), Some(Exhausted::Resident));
        b.restore(0, 0);
        assert!(b.admit(u64::MAX, 2).is_err());
        b.restore(1, 16);
        assert!(b.dispatch());
        assert!(!b.dispatch());
        assert_eq!(b.usage(), (2, 16));
        assert_eq!(b.failure(), Some(Exhausted::Dispatches));
        assert!(b.admit(0, 1).is_err());
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn live_handles_and_failed_submission() {
        let b = Rc::new(Budget::new(Some(16), Some(1)));
        let gpu = Gpu::for_budget(&b).unwrap();
        let x = gpu.upload(&[1., 2.]).unwrap();
        let (y, cmd) = gpu.prepare(crate::Op::Add, &x, &x).unwrap();
        drop(x);
        assert_eq!(gpu.resident_bytes(), 16);
        gpu.submit(std::slice::from_ref(&cmd)).unwrap();
        assert_eq!(y.download().unwrap(), [2., 4.]);
        drop(cmd);
        assert_eq!(gpu.resident_bytes(), 8);
        let (z, second) = gpu.prepare(crate::Op::Add, &y, &y).unwrap();
        assert!(gpu.submit(&[second]).is_err());
        assert_eq!(gpu.dispatches(), 1);
        assert_eq!(b.failure(), Some(Exhausted::Dispatches));
        drop((y, z));
        assert_eq!(gpu.resident_bytes(), 0);
        assert_eq!(b.usage(), (1, 16));
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn packed_tensor_uses_padded_bytes() {
        let b = Rc::new(Budget::new(Some(8), None));
        let mut gpu = Gpu::for_budget(&b).unwrap();
        Rc::get_mut(&mut gpu).unwrap().half_storage = true;
        let input = gpu.upload_half(&[1., 2., 3.]).unwrap();
        assert_eq!(b.usage(), (0, 8));
        assert!(gpu.upload(&[4.]).is_err());
        assert_eq!(gpu.resident_bytes(), 8);
        assert_eq!(b.failure(), Some(Exhausted::Resident));
        drop(input);
        assert_eq!(gpu.resident_bytes(), 0);
    }

    #[test]
    #[ignore = "requires a hardware GPU"]
    fn replay_cannot_submit_a_partial_graph() {
        let b = Rc::new(Budget::new(None, Some(3)));
        let mut gpu = Gpu::for_budget(&b).unwrap();
        Rc::get_mut(&mut gpu).unwrap().reuse = true;
        let x = gpu.upload(&[1., 2.]).unwrap();
        let (_a, first) = gpu.prepare(crate::Op::Add, &x, &x).unwrap();
        let (_b, second) = gpu.prepare(crate::Op::Multiply, &x, &x).unwrap();
        let commands = [first, second];
        gpu.submit(&commands).unwrap();
        assert_eq!(gpu.dispatches(), 2);
        let waits = gpu.waits.get();
        assert!(gpu.submit(&commands).is_err());
        assert_eq!(gpu.graph_replays.get(), 1);
        assert_eq!(gpu.waits.get(), waits);
        assert_eq!(b.failure(), Some(Exhausted::Dispatches));
        assert_eq!(gpu.dispatches(), 3);
    }
}
