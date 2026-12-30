//! Index every source before binding names. Canonical identifiers are owned
//! by the index and borrowed through lowering, including inline templates.
use crate::parser::{
    Declaration, Expr, Loop, Module, Pattern, Record, Statement, SymbolKind, Unit,
};
use crate::{Diagnostic, Token};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(crate) struct Program<'a> {
    pub package: Option<&'a str>,
    pub file_mode: bool,
    pub functions: Vec<Declaration<'a>>,
    pub calculations: Vec<Declaration<'a>>,
    pub records: Vec<Record<'a>>,
    pub owners: HashMap<&'a str, &'a str>,
    pub enums: HashMap<&'a str, Vec<&'a str>>,
    // Keep the source order of IR functions independent of dependency order.
    pub groups: Vec<(usize, usize)>,
    pub visible: Vec<HashMap<String, &'a str>>,
    pub calculation_groups: Vec<usize>,
}

struct Symbol {
    id: String,
    public: bool,
    kind: SymbolKind,
}
struct Namespace {
    name: String,
    symbols: HashMap<String, Symbol>,
}

impl Namespace {
    fn build(name: String, m: &Module) -> Result<Self, Diagnostic> {
        let mut symbols = HashMap::<String, Symbol>::new();
        for &(t, public, kind) in &m.symbols {
            if let Some(prev) = symbols.get(t.value) {
                let msg = if kind == SymbolKind::Function && prev.kind == SymbolKind::Function {
                    "FN-001 duplicate function symbol"
                } else {
                    "NS-001 NS-V002 duplicate symbol"
                };
                return Err(t.error("NAM-0001", format!("{msg} in {name}: {}", t.value)));
            }
            symbols.insert(
                t.value.to_owned(),
                Symbol {
                    id: format!("{name}::{}", t.value),
                    public,
                    kind,
                },
            );
        }
        Ok(Self { name, symbols })
    }
}

fn private(t: Token, s: &Symbol) -> Diagnostic {
    t.error(
        "NAM-0004",
        format!("NS-050 NS-V006 private symbol is not importable: {}", s.id),
    )
}

// Iterative DFS retains the cycle path even for long chains of modules.
fn check_cycles(
    modules: &[Module],
    ns: &[Namespace],
    ids: &HashMap<&str, usize>,
) -> Result<(), Diagnostic> {
    let mut done = vec![false; modules.len()];
    let mut active = vec![None; modules.len()];
    for root in 0..modules.len() {
        if done[root] {
            continue;
        }
        let mut stack = vec![(root, 0)];
        active[root] = Some(0);
        while let Some((i, next)) = stack.last_mut() {
            let Some(import) = modules[*i].imports.get(*next) else {
                done[*i] = true;
                active[*i] = None;
                stack.pop();
                continue;
            };
            *next += 1;
            let Some(&target) = ids.get(import.path.as_str()) else {
                continue;
            };
            if let Some(start) = active[target] {
                let mut path = stack[start..]
                    .iter()
                    .map(|&(id, _)| ns[id].name.as_str())
                    .collect::<Vec<_>>();
                path.push(&ns[target].name);
                return Err(import.at.error(
                    "NAM-0001",
                    format!("PV-8 CircularImport: {}", path.join(" -> ")),
                ));
            }
            if !done[target] {
                active[target] = Some(stack.len());
                stack.push((target, 0));
            }
        }
    }
    Ok(())
}

struct Scope<'n> {
    local: &'n Namespace,
    modules: &'n HashMap<&'n str, usize>,
    namespaces: &'n [Namespace],
    aliases: HashMap<String, (&'n Namespace, Option<&'n str>)>,
    exposed: HashMap<String, &'n Symbol>,
}
impl<'n> Scope<'n> {
    fn imports(&mut self, m: &Module, packaged: bool) -> Result<(), Diagnostic> {
        let mut registered = HashSet::new();
        let mut ambiguous = Vec::new();
        for import in &m.imports {
            let t = import.at;
            let path = import.path.as_str();
            if t.value == "runtime" {
                return Err(t.error("NAM-0001", "RV-2 RuntimeNamespaceCannotBeImported"));
            }
            let (parent, last) = path.rsplit_once('.').unwrap_or(("", path));
            let alias = import.alias.unwrap_or(last);
            let target = self
                .modules
                .get(path)
                .map(|&i| (&self.namespaces[i], None))
                .or_else(|| {
                    let ns = &self.namespaces[*self.modules.get(parent)?];
                    let (key, s) = ns.symbols.get_key_value(last)?;
                    Some((ns, Some((key.as_str(), s))))
                });
            let mut expose = Vec::new();
            if let Some((ns, selection)) = target {
                if let Some((key, s)) = selection {
                    if !s.public {
                        return Err(private(t, s));
                    }
                    expose.push((alias, s));
                    if import.alias.is_some() {
                        self.aliases.insert(alias.to_owned(), (ns, Some(key)));
                    }
                } else {
                    if !ns.symbols.is_empty() && !ns.symbols.values().any(|s| s.public) {
                        return Err(t.error(
                            "NAM-0001",
                            format!("NS-050 NS-V006 module exports no public symbols: {path}"),
                        ));
                    }
                    self.aliases.insert(alias.to_owned(), (ns, None));
                    if import.alias.is_none() {
                        expose.extend(
                            ns.symbols
                                .iter()
                                .filter(|(_, s)| s.public)
                                .map(|(k, s)| (k.as_str(), s)),
                        );
                    }
                }
            } else if packaged {
                return Err(t.error("NAM-0002", format!("PV-4 ModuleNotFound: {path}")));
            } else if parent.is_empty() || self.modules.contains_key(t.value) {
                return Err(t.error(
                    "NAM-0002",
                    format!("NS-020 NS-V003 import target does not exist: {path}"),
                ));
            }
            if !registered.insert(alias) || self.local.symbols.contains_key(alias) {
                return Err(t.error(
                    "NAM-0001",
                    format!("NS-021 NS-V004 alias conflicts with existing name: {alias}"),
                ));
            }
            for (key, s) in expose {
                if self
                    .exposed
                    .insert(key.to_owned(), s)
                    .is_some_and(|prev| prev.id != s.id)
                {
                    ambiguous.push(key);
                }
            }
        }
        if let Some(key) = ambiguous.into_iter().min() {
            return Err(m.name.error(
                "NAM-0001",
                format!("NS-040 NS-V007 ambiguous imported symbol: {key}"),
            ));
        }
        Ok(())
    }

    fn lookup(&self, path: &[Token], name: Token) -> Result<&'n Symbol, Diagnostic> {
        let key = name.value;
        if path.is_empty() {
            return self.symbol(key).ok_or_else(|| {
                name.error("NATIVE-UNSUPPORTED", format!("unresolved function: {key}"))
            });
        }
        let parts = path.iter().map(|t| t.value).collect::<Vec<_>>();
        let prefix = parts.join("::");
        let direct = self
            .modules
            .get(parts.join(".").as_str())
            .map(|&id| &self.namespaces[id]);
        let alias = self
            .aliases
            .get(&prefix)
            .filter(|(_, only)| only.is_none_or(|item| item == key))
            .map(|(ns, _)| *ns);
        for ns in [alias, direct].into_iter().flatten() {
            if let Some(s) = ns.symbols.get(key) {
                if ns.name != self.local.name && !s.public {
                    return Err(private(name, s));
                }
                return Ok(s);
            }
        }
        Err(name.error(
            "NAM-0003",
            format!("NS-030 NS-V005 qualified target does not exist: {prefix}::{key}"),
        ))
    }

    fn symbol(&self, key: &str) -> Option<&'n Symbol> {
        self.local
            .symbols
            .get(key)
            .or_else(|| self.exposed.get(key).copied())
    }

    fn pattern<'a>(&self, p: &mut Pattern<'a>) -> Result<(), Diagnostic>
    where
        'n: 'a,
    {
        match p {
            Pattern::Variant(t, _) => {
                let s = self
                    .symbol(t.value)
                    .filter(|s| s.kind == SymbolKind::Enum)
                    .ok_or_else(|| t.error("TYP-0001", "PT-009 undefined namespace"))?;
                t.value = s.id.rsplit("::").next().unwrap();
            }
            Pattern::Record(t, fields) => {
                let s = self
                    .symbol(t.value)
                    .filter(|s| s.kind == SymbolKind::Record)
                    .ok_or_else(|| t.error("TYP-0001", "SP-101 undefined struct"))?;
                t.value = s.id.rsplit("::").next().unwrap();
                for (_, sub) in fields {
                    self.pattern(sub)?;
                }
            }
            Pattern::Or(items) => {
                for item in items {
                    self.pattern(item)?;
                }
            }
            Pattern::Some(inner) => self.pattern(inner)?,
            _ => (),
        }
        Ok(())
    }

    fn expression<'a>(&self, e: &mut Expr<'a>) -> Result<(), Diagnostic>
    where
        'n: 'a,
    {
        match e {
            Expr::Call(path, t, args, _) => {
                let symbol = self.lookup(path, *t)?;
                if symbol.kind != SymbolKind::Function {
                    return Err(t.error("NATIVE-UNSUPPORTED", "call target is not a function"));
                }
                t.value = &symbol.id;
                for arg in args {
                    self.expression(arg)?;
                }
            }
            Expr::Qualified(path, t) => {
                let s = self.lookup(path, *t)?;
                if s.kind != SymbolKind::Calculation {
                    return Err(t.error("NATIVE-UNSUPPORTED", "expected a calculation reference"));
                }
            }
            Expr::Collection(_, args) | Expr::BuiltinCall(_, _, args, _) => {
                for arg in args {
                    self.expression(arg)?;
                }
            }
            Expr::Struct(t, fields) => {
                let s = self
                    .symbol(t.value)
                    .filter(|s| s.kind == SymbolKind::Record)
                    .ok_or_else(|| {
                        t.error("TYP-0001", format!("TV-4 unknown struct type: {}", t.value))
                    })?;
                t.value = s.id.rsplit("::").next().unwrap();
                for (_, arg) in fields {
                    self.expression(arg)?;
                }
            }
            Expr::Member(inner, _) => {
                if let Expr::Atom(t) = inner.as_mut() {
                    if let Some(s) = self.symbol(t.value).filter(|s| s.kind == SymbolKind::Enum) {
                        t.value = s.id.rsplit("::").next().unwrap();
                    } else if self.namespaces.iter().any(|n| {
                        n.symbols
                            .get(t.value)
                            .is_some_and(|s| s.kind == SymbolKind::Enum)
                    }) {
                        return Err(t.error("TYP-0001", "ESR-002 unknown enum"));
                    }
                }
                self.expression(inner)?;
            }
            Expr::Unary(_, inner) => self.expression(inner)?,
            Expr::Binary(_, a, b) => {
                self.expression(a)?;
                self.expression(b)?;
            }
            Expr::Atom(_) | Expr::Float(_) | Expr::String(_) => (),
        }
        Ok(())
    }
    fn statements<'a>(&self, body: &mut [Statement<'a>]) -> Result<(), Diagnostic>
    where
        'n: 'a,
    {
        for stmt in body {
            match stmt {
                Statement::Assign { value, .. }
                | Statement::Eval(value)
                | Statement::Exit(_, value) => self.expression(value)?,
                Statement::Update(_, target, value) => {
                    self.expression(target)?;
                    self.expression(value)?;
                }
                Statement::If(_, arms, other) => {
                    for (test, body) in arms {
                        self.expression(test)?;
                        self.statements(body)?;
                    }
                    if let Some(body) = other {
                        self.statements(body)?;
                    }
                }
                Statement::Repeat(_, kind, body) => {
                    if let Loop::For(_, e) | Loop::While(e) = kind {
                        self.expression(e)?;
                    }
                    self.statements(body)?;
                }
                Statement::Match(_, subject, arms) => {
                    self.expression(subject)?;
                    for arm in arms {
                        self.pattern(&mut arm.pattern)?;
                        if let Some(g) = &mut arm.guard {
                            self.expression(g)?;
                        }
                        self.statements(&mut arm.body)?;
                    }
                }
                Statement::Transfer(_) => (),
            }
        }
        Ok(())
    }
}

pub(crate) fn lower(
    units: Vec<Unit>,
    optimize: bool,
    file_mode: bool,
) -> Result<serde_json::Value, Diagnostic> {
    let mut package = None;
    let mut modules = Vec::new();
    for unit in units {
        if let Some(t) = unit.package {
            if package.replace(t.value).is_some_and(|prev| prev != t.value) {
                return Err(t.error(
                    "PAR-0004",
                    "PV-2 package declaration conflicts across source files",
                ));
            }
        }
        modules.extend(unit.modules);
    }
    let mut names = HashSet::new();
    let mut namespaces = Vec::new();
    for m in &modules {
        let name = package.map_or_else(
            || m.name.value.to_owned(),
            |p| format!("{p}.{}", m.name.value),
        );
        if !names.insert(name.clone()) {
            return Err(m
                .name
                .error("NAM-0001", "NS-001 NS-V002 duplicate module namespace"));
        }
        namespaces.push(Namespace::build(name, m)?);
    }
    let ids = namespaces
        .iter()
        .enumerate()
        .map(|(i, n)| (n.name.as_str(), i))
        .collect();
    check_cycles(&modules, &namespaces, &ids)?;
    let mut program = Program {
        package,
        file_mode,
        ..Default::default()
    };
    let mut calculations = HashSet::new();
    for (i, mut m) in modules.into_iter().enumerate() {
        let local = &namespaces[i];
        let mut scope = Scope {
            local,
            modules: &ids,
            namespaces: &namespaces,
            aliases: HashMap::new(),
            exposed: HashMap::new(),
        };
        scope.imports(&m, package.is_some())?;
        for d in &mut m.functions {
            d.name.value = &local.symbols[d.name.value].id;
        }
        let mut visible = HashMap::new();
        for d in &m.calculations {
            if !calculations.insert(d.name.value) {
                return Err(d.name.error(
                    "NATIVE-UNSUPPORTED",
                    "duplicate calculation ID across modules",
                ));
            }
            visible.insert(d.name.value.to_owned(), d.name.value);
            program.calculation_groups.push(i);
        }
        for (key, s) in &scope.exposed {
            if s.kind == SymbolKind::Calculation {
                visible
                    .entry(key.clone())
                    .or_insert(s.id.rsplit("::").next().unwrap());
            }
        }
        for d in m.functions.iter_mut().chain(&mut m.calculations) {
            scope.statements(&mut d.body)?;
        }
        program.visible.push(visible);
        for name in m
            .records
            .iter()
            .map(|r| r.name.value)
            .chain(m.enums.keys().copied())
        {
            if program.owners.insert(name, &local.name).is_some() {
                return Err(m
                    .name
                    .error("NATIVE-UNSUPPORTED", "duplicate type name across modules"));
            }
        }
        program
            .groups
            .push((m.functions.len(), m.calculations.len()));
        program.enums.extend(m.enums);
        program.records.extend(m.records);
        program.functions.extend(m.functions);
        program.calculations.extend(m.calculations);
    }
    crate::ir::lower(program, optimize)
}
