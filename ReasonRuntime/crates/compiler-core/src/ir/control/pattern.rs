//! Check each arm against the subject and expose bindings only in that arm.
use super::{Context, Scope};
use crate::parser::{Arm, Pattern, Type};
use crate::{Diagnostic, Token};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

type Bindings<'a> = HashMap<&'a str, Type>;
impl Context<'_, '_> {
    fn pattern<'a>(
        &self,
        p: &Pattern<'a>,
        ty: &Type,
        at: Token,
        names: &mut Bindings<'a>,
    ) -> Result<Value, Diagnostic> {
        let error = |msg: &str| at.error("TYP-0001", msg);
        Ok(match p {
            Pattern::Wildcard | Pattern::Default => json!({"kind":"wildcard"}),
            Pattern::Binding(t) => {
                if names.insert(t.value, ty.clone()).is_some() {
                    return Err(error("SP-106 duplicate semantic field symbol"));
                }
                json!({"kind":"binding","name":t.value})
            }
            Pattern::Name(t) => {
                return Err(error(
                    if self.enums.values().any(|v| v.contains(&t.value)) {
                        "NonExhaustiveMatch ESR-003 enum variants must be qualified"
                    } else {
                        "PT-004 undefined identifier pattern"
                    },
                ))
            }
            Pattern::Literal(kind, value) => {
                if !ty.accepts(kind) {
                    return Err(error("PT-005 literal type mismatch"));
                }
                json!({"kind":"literal","value_kind":format!("{kind:?}").to_lowercase(),"value":value})
            }
            Pattern::Range(kind, lo, hi, inclusive) => {
                if ty != kind {
                    return Err(error("RP-001 range endpoints must match input type"));
                }
                json!({"kind":"range","lower":lo,"upper":hi,"lower_inclusive":true,"upper_inclusive":inclusive})
            }
            Pattern::Variant(name, variant) => {
                let variants = self
                    .enums
                    .get(name.value)
                    .ok_or_else(|| error("PT-009 undefined namespace"))?;
                if !variants.contains(&variant.value) {
                    return Err(error("PT-010 ESR-001 undefined enum variant"));
                }
                json!({"kind":"enum_value","enum_name":name.value,"variant_name":variant.value})
            }
            Pattern::Some(inner) => {
                let Type::Optional(item) = ty else {
                    return Err(error(
                        "OPM-002 optional pattern requires optional match value",
                    ));
                };
                json!({"kind":"optional_some","pattern":self.pattern(inner,item,at,names)?})
            }
            Pattern::None => {
                if !matches!(ty, Type::Optional(_)) {
                    return Err(error(
                        "OPM-003 optional pattern requires optional match value",
                    ));
                }
                json!({"kind":"optional_none"})
            }
            Pattern::Record(name, fields) => {
                let record = self
                    .records
                    .get(name.value)
                    .ok_or_else(|| error("SP-101 undefined struct"))?;
                if !matches!(ty,Type::Named(n) if n.as_ref()==name.value) {
                    return Err(error("SP-104 field type mismatch"));
                }
                let mut out = json!({});
                for (field, sub) in fields {
                    let (_, kind) = record
                        .fields
                        .iter()
                        .find(|(k, _)| k.value == field.value)
                        .ok_or_else(|| error("SP-102 unknown struct field"))?;
                    out[field.value] = self.pattern(sub, kind, *field, names).map_err(|e| {
                        if e.message.starts_with("PT-005") {
                            error("SP-104 field type mismatch")
                        } else {
                            e
                        }
                    })?;
                }
                json!({"kind":"struct","type_name":name.value,"fields":out})
            }
            Pattern::Or(options) => {
                let mut common = None;
                let mut alternatives = Vec::new();
                let mut seen = HashSet::new();
                for option in options {
                    if option.family() != options[0].family() {
                        return Err(error("OP-003 incompatible or-pattern alternatives"));
                    }
                    let mut local = names.clone();
                    let ir = self.pattern(option, ty, at, &mut local)?;
                    if !seen.insert(ir.clone()) {
                        return Err(error("OP-004 DuplicateOrPattern"));
                    }
                    if common.as_ref().is_some_and(|other| other != &local) {
                        return Err(error("OP-002 IncompatibleBindingEnvironment"));
                    }
                    common = Some(local);
                    alternatives.push(ir);
                }
                if let Some(env) = common {
                    *names = env;
                }
                json!({"kind":"or","alternatives":alternatives})
            }
        })
    }

    pub(super) fn checked_arms<'a>(
        &self,
        at: Token,
        ty: &Type,
        arms: &[Arm<'a>],
        outer: &Scope<'a>,
    ) -> Result<Vec<(Value, Scope<'a>)>, Diagnostic> {
        let error = |msg: &str| at.error("TYP-0001", msg);
        if arms.is_empty() {
            return Err(error("MT-002 MatchNode requires at least one arm"));
        }
        let mut seen = HashSet::new();
        let mut result = Vec::new();
        let mut total = false;
        for (i, arm) in arms.iter().enumerate() {
            let mut names = Bindings::new();
            let ir = self.pattern(&arm.pattern, ty, arm.at, &mut names)?;
            let mut scope = outer.clone();
            scope.immutable.extend(names.keys().copied());
            scope.bindings.extend(names);
            if arm.guard.is_none() {
                let rest = &arms[i + 1..];
                if !rest.is_empty() {
                    match arm.pattern {
                        Pattern::Default
                            if rest.iter().any(|a| matches!(a.pattern, Pattern::Default)) =>
                        {
                            return Err(error("PT-003 MSI-003 multiple default"))
                        }
                        Pattern::Default => return Err(error("PT-002 MSI-002 default not last")),
                        Pattern::Wildcard
                            if rest.iter().any(|a| matches!(a.pattern, Pattern::Wildcard)) =>
                        {
                            return Err(error("PT-006 duplicate wildcard"))
                        }
                        Pattern::Wildcard => return Err(error("CV-7 PT-007 unreachable pattern")),
                        _ => (),
                    }
                }
                let alternatives = ir["alternatives"]
                    .as_array()
                    .map_or(std::slice::from_ref(&ir), Vec::as_slice);
                for p in alternatives {
                    if !seen.insert(p.clone()) {
                        return Err(error("CV-5 PT-001 MSI-001 duplicate pattern"));
                    }
                    total |= irrefutable(p);
                }
            }
            result.push((ir, scope));
        }
        // A guard can fail, so only unconditional alternatives establish coverage.
        if !total {
            let mut missing = Vec::new();
            match ty {
                Type::Optional(_) => {
                    for k in ["optional_some", "optional_none"] {
                        if !seen.iter().any(|p| p["kind"] == k) {
                            return Err(error("OV-5 NonExhaustiveOptionalMatch"));
                        }
                    }
                }
                Type::Bool => {
                    for b in [true, false] {
                        if !seen.iter().any(|p| p["value"] == b) {
                            missing.push(b.to_string());
                        }
                    }
                }
                Type::Named(name) => {
                    let Some(variants) = self.enums.get(name.as_ref()) else {
                        return Err(error("TV-8 NonExhaustiveStructMatch"));
                    };
                    for v in variants {
                        if !seen
                            .iter()
                            .any(|p| p["enum_name"] == name.as_ref() && p["variant_name"] == *v)
                        {
                            missing.push(format!("{name}.{v}"));
                        }
                    }
                }
                _ => (),
            }
            if !missing.is_empty() {
                return Err(error(&format!(
                    "TV-7 NonExhaustiveMatch Missing: {}",
                    missing.join(", ")
                )));
            }
        }
        Ok(result)
    }
}

fn irrefutable(p: &Value) -> bool {
    match p["kind"].as_str() {
        Some("wildcard" | "binding") => true,
        Some("struct") => p["fields"]
            .as_object()
            .is_some_and(|fields| fields.values().all(irrefutable)),
        _ => false,
    }
}
