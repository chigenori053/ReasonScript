//! NCHW convolution and pooling parameters after runtime shape validation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Window {
    pub input: [usize; 4],
    pub output: [usize; 4],
    pub kernel: [usize; 2],
    pub stride: [usize; 2],
    pub padding: [usize; 2],
    pub dilation: [usize; 2],
}

impl Window {
    pub(crate) fn validate(self, len: usize) -> Result<usize, String> {
        let count = |shape: [usize; 4]| shape.into_iter().try_fold(1usize, usize::checked_mul);
        if self.input.contains(&0)
            || self.output.contains(&0)
            || self.input[0] != self.output[0]
            || count(self.input) != Some(len)
            || self.kernel.contains(&0)
            || self.stride.contains(&0)
            || self.dilation.contains(&0)
        {
            return Err("invalid spatial tensor dimensions".into());
        }
        for d in 0..2 {
            let padded = self.input[2 + d] as u128 + 2 * self.padding[d] as u128;
            let effective = (self.kernel[d] - 1) as u128 * self.dilation[d] as u128 + 1;
            if padded > u32::MAX as u128
                || effective > padded
                || self.stride[d] > u32::MAX as usize
                || self.dilation[d] > u32::MAX as usize
                || (padded - effective) / self.stride[d] as u128 + 1 != self.output[2 + d] as u128
            {
                return Err("invalid GPU spatial window".into());
            }
        }
        count(self.output).ok_or_else(|| "spatial output overflow".into())
    }

    pub(crate) fn params(self, p: &mut [u32; 20]) {
        p[0] = self.output.iter().product::<usize>() as u32;
        p[1] = self.input[1] as u32;
        p[2] = self.output[1] as u32;
        p[8..10].copy_from_slice(&[self.input[2] as u32, self.input[3] as u32]);
        p[10..12].copy_from_slice(&[self.output[2] as u32, self.output[3] as u32]);
        p[12..14].copy_from_slice(&self.kernel.map(|v| v as u32));
        p[14..16].copy_from_slice(&self.stride.map(|v| v as u32));
        p[16..18].copy_from_slice(&self.padding.map(|v| v as u32));
        p[18..20].copy_from_slice(&self.dilation.map(|v| v as u32));
    }
}
