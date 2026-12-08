//! Apifox Helper rules (`.apifox-helper.properties`, the easy-yapi rule format).
//!
//! Supported: the simple rule syntax of the official plugin —
//! `#tag` (Javadoc tag), `@Annotation` / `@Annotation#attr`, `!` negation,
//! literals, `key[filter]=value`, `${var}` properties, `\` continuation lines,
//! ```` ``` ```` blocks, `properties.additional` and the legacy key names.
//! `groovy:` / `js:` scripts (rule values and filters) cannot run inside the
//! plugin; such rules are skipped and counted in [`Rules::unsupported`].

use std::collections::{BTreeMap, HashMap};

use crate::java::{ann_attr, split_top_level, Ann};

/// One `key[filter]=value` line.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub key: String,
    pub filter: Option<String>,
    pub value: String,
}

/// The rules that apply to one source file: its own module's config first,
/// then the configs of the parent directories up to the project root.
#[derive(Debug, Clone, Default)]
pub struct Rules {
    pub rules: Vec<Rule>,
    pub vars: HashMap<String, String>,
    /// Config files the rules came from (project-relative).
    pub sources: Vec<String>,
    /// Rules skipped because they need a script engine (`groovy:` / `js:`).
    pub unsupported: usize,
}

/// What a rule is evaluated against (`it` in the official documentation).
pub struct Ctx<'a> {
    /// Simple name: class / method / parameter / field name.
    pub name: &'a str,
    /// Qualified class name for class targets (`com.x.UserType`), else empty.
    pub qualified: String,
    pub anns: &'a [Ann],
    /// Imports of the declaring file, to tell `@com.a.Foo` from `@com.b.Foo`.
    pub imports: &'a [String],
    /// Javadoc tags of the target; `deprecated` / `return` included.
    pub tags: Option<&'a BTreeMap<String, String>>,
    /// Extra tag values (`return`, `deprecated` of a method).
    pub extra_tags: Vec<(&'static str, String)>,
}

impl<'a> Ctx<'a> {
    pub fn new(name: &'a str, anns: &'a [Ann], imports: &'a [String]) -> Self {
        Self { name, qualified: String::new(), anns, imports, tags: None, extra_tags: Vec::new() }
    }

    pub fn tags(mut self, tags: &'a BTreeMap<String, String>) -> Self {
        self.tags = Some(tags);
        self
    }

    pub fn qualified(mut self, qualified: String) -> Self {
        self.qualified = qualified;
        self
    }

    pub fn extra(mut self, tag: &'static str, value: String) -> Self {
        self.extra_tags.push((tag, value));
        self
    }

    fn tag(&self, name: &str) -> Option<String> {
        if let Some(v) = self.tags.and_then(|t| t.get(name)) {
            return Some(v.clone());
        }
        self.extra_tags
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.clone())
    }
}

/// Result of evaluating one rule expression.
#[derive(Debug, Clone, PartialEq)]
enum Eval {
    /// Tag / annotation / attribute absent.
    Missing,
    /// `groovy:` / `js:` / `#regex:` — not evaluated.
    Unsupported,
    /// Values read from the code (array annotation values give several).
    Values(Vec<String>),
    /// A literal from the config.
    Literal(String),
}

impl Eval {
    fn truthy(&self, name: &str) -> bool {
        match self {
            Eval::Missing | Eval::Unsupported => false,
            Eval::Values(list) => {
                list.is_empty() || !list.iter().all(|v| is_false(v))
            }
            Eval::Literal(text) => {
                let t = text.trim();
                if t.eq_ignore_ascii_case("true") {
                    true
                } else if is_false(t) || t.is_empty() {
                    false
                } else {
                    // `field.ignore=log` ignores the field named `log`.
                    t == name
                }
            }
        }
    }

    fn strings(self) -> Vec<String> {
        match self {
            Eval::Values(list) => list,
            Eval::Literal(text) => vec![text],
            _ => Vec::new(),
        }
    }
}

fn is_false(v: &str) -> bool {
    v.trim().eq_ignore_ascii_case("false")
}

/// Old key names of the official plugin, mapped to the current ones.
fn canonical_key(key: &str) -> &str {
    match key {
        "api.tag" => "api.tags",
        "method.doc" => "method.description",
        "method.content.type" => "method.defaultContentType",
        "param.default.value" => "param.defaultValue",
        "param.doc" => "param.description",
        "param.http.type" => "param.type",
        "field.default.value" => "field.defaultValue",
        "field.demo" => "field.example",
        "field.doc" => "field.description",
        "json.rule.field.ignore" => "field.ignore",
        "json.rule.field.name" => "field.name",
        "class.doc" => "json.rule.class.description",
        other => other,
    }
}

/// Keys the plugin understands; other `key=value` lines are properties
/// (`${key}` placeholders), like in the official plugin.
pub const SUPPORTED_KEYS: &[&str] = &[
    "folder.name",
    "class.prefix.path",
    "ignore",
    "module",
    "api.name",
    "api.tags",
    "api.status",
    "method.description",
    "method.defaultContentType",
    "method.default.http.method",
    "method.additional.header",
    "method.additional.param",
    "method.return",
    "method.return.main",
    "method.return.body.type",
    "path.multi",
    "param.defaultValue",
    "param.description",
    "param.type",
    "param.ignore",
    "param.required",
    "field.order",
    "field.defaultValue",
    "field.example",
    "field.description",
    "field.ignore",
    "field.mock",
    "field.mock.resolveProperty",
    "field.name",
    "field.required",
    "constant.field.ignore",
    "field.schema.title",
    "field.schema.min.length",
    "field.schema.max.length",
    "field.schema.format",
    "field.schema.pattern",
    "field.schema.const",
    "field.schema.read.only",
    "field.schema.write.only",
    "enum.use.custom",
    "enum.use.by.type",
    "enum.use.ordinal",
    "enum.use.name",
    "json.rule.convert",
    "json.rule.enum.convert",
    "json.rule.class.description",
    "api.tags.delimiter",
    "auto.format.url",
    "http.timeOut",
];

/// Keys that only exist as script hooks or features outside this plugin.
const SCRIPT_ONLY_KEYS: &[&str] = &[
    "api.class.parse.before",
    "api.class.parse.after",
    "api.method.parse.before",
    "api.method.parse.after",
    "api.param.parse.before",
    "api.param.parse.after",
    "export.after",
    "http.call.before",
    "http.call.after",
    "json.class.parse.before",
    "json.class.parse.after",
    "json.field.parse.before",
    "json.field.parse.after",
    "json.method.parse.before",
    "json.method.parse.after",
    "field.order.with",
    "method.request.replace",
    "method.response.replace",
    "field.schema.permit.null",
    "mdoc.class.filter",
    "mdoc.method.path",
    "mdoc.method.http.method",
];

fn is_script(expr: &str) -> bool {
    let t = expr.trim_start();
    t.starts_with("groovy:")
        || t.starts_with("groovy=")
        || t.starts_with("js:")
        || t.starts_with("js=")
        || t.starts_with("#regex:")
        || t.starts_with("!groovy:")
        || t.starts_with("!js:")
}

impl Rules {
    /// Parses one config file. `dir` is the config's directory (project
    /// relative, `""` = root): it replaces `${module_path}`. `load` reads the
    /// files named by `properties.additional` (project-relative paths).
    pub fn parse<F>(text: &str, dir: &str, source: &str, load: &mut F) -> Rules
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut out = Rules { sources: vec![source.to_string()], ..Default::default() };
        out.read_properties(text, dir, load, 0);
        out
    }

    fn read_properties<F>(&mut self, text: &str, dir: &str, load: &mut F, depth: u32)
    where
        F: FnMut(&str) -> Option<String>,
    {
        for line in logical_lines(text) {
            let Some((raw_key, value)) = split_key_value(&line) else { continue };
            let (key, filter) = split_filter(raw_key.trim());
            let key = canonical_key(key.trim()).to_string();
            let value = value.trim().to_string();
            if key == "properties.additional" {
                if depth < 4 {
                    let path = normalize_path(&value.replace("${module_path}", dir));
                    if let Some(extra) = load(&path) {
                        if path.ends_with(".yml") || path.ends_with(".yaml") {
                            for (k, v) in flatten_yaml(&extra) {
                                self.vars.entry(k).or_insert(v);
                            }
                        } else {
                            self.read_properties(&extra, dir, load, depth + 1);
                        }
                    }
                }
                continue;
            }
            if SCRIPT_ONLY_KEYS.contains(&key.as_str())
                || is_script(&value)
                || filter.as_deref().is_some_and(is_script)
            {
                self.unsupported += 1;
            }
            if filter.is_none() {
                self.vars.insert(key.clone(), value.clone());
            }
            if SUPPORTED_KEYS.contains(&key.as_str()) {
                self.rules.push(Rule { key, filter, value });
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty() && self.sources.is_empty()
    }

    /// Appends a parent directory's rules after the nearer ones.
    pub fn extend(&mut self, parent: &Rules) {
        self.rules.extend(parent.rules.iter().cloned());
        for (k, v) in &parent.vars {
            self.vars.entry(k.clone()).or_insert_with(|| v.clone());
        }
        self.sources.extend(parent.sources.iter().cloned());
        self.unsupported += parent.unsupported;
    }

    pub fn has(&self, key: &str) -> bool {
        self.rules.iter().any(|r| r.key == key)
    }

    /// A target-less setting (`api.tags.delimiter`, `path.multi=first` ...).
    pub fn simple(&self, key: &str) -> Option<String> {
        self.rules
            .iter()
            .find(|r| r.key == key && r.filter.is_none() && !is_script(&r.value))
            .and_then(|r| self.substitute(&r.value))
    }

    /// `true` when any matching rule evaluates to true.
    pub fn bool(&self, key: &str, ctx: &Ctx) -> bool {
        self.matching(key, ctx).any(|r| self.eval(&r.value, ctx).truthy(ctx.name))
    }

    /// First non-empty value of the matching rules.
    pub fn str(&self, key: &str, ctx: &Ctx) -> Option<String> {
        self.matching(key, ctx)
            .flat_map(|r| self.eval(&r.value, ctx).strings())
            .map(|v| v.trim().to_string())
            .find(|v| !v.is_empty())
    }

    /// Every non-empty value of every matching rule, in order.
    pub fn strs(&self, key: &str, ctx: &Ctx) -> Vec<String> {
        self.matching(key, ctx)
            .flat_map(|r| self.eval(&r.value, ctx).strings())
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .collect()
    }

    /// `json.rule.convert[java.util.Date]=java.lang.String` pairs (literal filters).
    pub fn converts(&self) -> Vec<(String, String)> {
        self.rules
            .iter()
            .filter(|r| r.key == "json.rule.convert")
            .filter_map(|r| {
                let from = r.filter.as_ref()?;
                if is_script(from) || is_script(&r.value) || from.starts_with('#') || from.starts_with('@') {
                    return None;
                }
                Some((from.trim().to_string(), self.substitute(&r.value)?))
            })
            .collect()
    }

    /// `${var}` substitution. `None` when a placeholder cannot be resolved.
    pub fn substitute(&self, text: &str) -> Option<String> {
        self.substitute_depth(text, 0)
    }

    /// Like [`Rules::substitute`], keeping unresolved placeholders verbatim.
    pub fn substitute_lenient(&self, text: &str) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find('}') else {
                out.push_str(&rest[start..]);
                return out;
            };
            let name = &after[..end];
            match self.substitute(&format!("${{{name}}}")) {
                Some(v) => out.push_str(&v),
                None => out.push_str(&rest[start..start + 2 + end + 1]),
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        out
    }

    fn substitute_depth(&self, text: &str, depth: u32) -> Option<String> {
        if !text.contains("${") {
            return Some(text.to_string());
        }
        if depth > 8 {
            return None;
        }
        let mut out = String::new();
        let mut rest = text;
        while let Some(start) = rest.find("${") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let end = after.find('}')?;
            let name = &after[..end];
            // `${name:default}` like Spring.
            let (name, default) = match name.split_once(':') {
                Some((n, d)) => (n, Some(d)),
                None => (name, None),
            };
            match self.vars.get(name) {
                Some(v) => out.push_str(&self.substitute_depth(v, depth + 1)?),
                None => out.push_str(default?),
            }
            rest = &after[end + 1..];
        }
        out.push_str(rest);
        Some(out)
    }

    fn matching<'r>(&'r self, key: &'r str, ctx: &'r Ctx<'r>) -> impl Iterator<Item = &'r Rule> + 'r {
        self.rules
            .iter()
            .filter(move |r| r.key == key && self.filter_passes(r.filter.as_deref(), ctx))
    }

    fn filter_passes(&self, filter: Option<&str>, ctx: &Ctx) -> bool {
        let Some(filter) = filter else { return true };
        let f = filter.trim();
        if f.is_empty() {
            return true;
        }
        if is_script(f) {
            return false;
        }
        if f.starts_with('#') || f.starts_with('@') || f.starts_with('!') {
            return self.eval(f, ctx).truthy(ctx.name);
        }
        // A bare name: the target class (`enum.use.custom[com.x.UserType]`)
        // or member name.
        let Some(f) = self.substitute(f) else { return false };
        f == ctx.qualified
            || f == ctx.name
            || (!ctx.qualified.is_empty()
                && !f.contains('.')
                && ctx.qualified.rsplit('.').next() == Some(f.as_str()))
    }

    fn eval(&self, expr: &str, ctx: &Ctx) -> Eval {
        let e = expr.trim();
        if is_script(e) {
            return Eval::Unsupported;
        }
        if let Some(rest) = e.strip_prefix('!') {
            return match self.eval(rest, ctx) {
                Eval::Unsupported => Eval::Unsupported,
                inner => Eval::Literal((!inner.truthy(ctx.name)).to_string()),
            };
        }
        if let Some(tag) = e.strip_prefix('#') {
            return match ctx.tag(tag.trim()) {
                Some(v) => Eval::Values(vec![v]),
                None => Eval::Missing,
            };
        }
        if let Some(rest) = e.strip_prefix('@') {
            let (name, attr) = match rest.split_once('#') {
                Some((n, a)) => (n.trim(), Some(a.trim())),
                None => (rest.trim(), None),
            };
            let Some(ann) = ctx
                .anns
                .iter()
                .find(|a| ann_matches(&a.name, name, ctx.imports))
            else {
                return Eval::Missing;
            };
            return match ann_value(ann, attr.unwrap_or("value")) {
                Some(values) => Eval::Values(values),
                None if attr.is_none() => Eval::Values(Vec::new()),
                None => Eval::Missing,
            };
        }
        match self.substitute(e) {
            Some(v) => Eval::Literal(v),
            None => Eval::Missing,
        }
    }
}

/// `@RequiresPermissions` in source vs `com.acme...RequiresPermissions` in a
/// rule: simple names must match; when the file imports that simple name the
/// import must be the rule's class.
pub fn ann_matches(source_name: &str, rule_name: &str, imports: &[String]) -> bool {
    let rule_simple = rule_name.rsplit('.').next().unwrap_or(rule_name);
    if source_name.contains('.') {
        return source_name == rule_name
            || (!rule_name.contains('.') && source_name.rsplit('.').next() == Some(rule_simple));
    }
    if source_name != rule_simple {
        return false;
    }
    if !rule_name.contains('.') {
        return true;
    }
    match imports.iter().find(|i| i.rsplit('.').next() == Some(source_name)) {
        Some(import) => import == rule_name,
        None => true,
    }
}

/// Annotation attribute as strings: `"a"` -> `[a]`, `{"a", "b"}` -> `[a, b]`.
/// `value` falls back to the positional argument (`@ApiOperation("x")`).
pub fn ann_value(ann: &Ann, attr: &str) -> Option<Vec<String>> {
    let raw = ann_attr(&ann.args, attr).or_else(|| {
        if attr == "value" && !ann.args.trim().is_empty() && !has_named_args(&ann.args) {
            Some(ann.args.trim().to_string())
        } else {
            None
        }
    })?;
    let t = raw.trim();
    if let Some(inner) = t.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        return Some(split_top_level(inner, ',').iter().map(|v| literal(v)).collect());
    }
    Some(vec![literal(t)])
}

fn has_named_args(args: &str) -> bool {
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let chars: Vec<char> = args.chars().collect();
    for (i, c) in chars.iter().copied().enumerate() {
        if let Some(q) = quote {
            if c == '\\' {
                continue;
            }
            if c == q && (i == 0 || chars[i - 1] != '\\') {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' | '{' | '[' => depth += 1,
            ')' | '}' | ']' => depth -= 1,
            '=' if depth == 0 => {
                let next = chars.get(i + 1).copied();
                let prev = if i > 0 { chars[i - 1] } else { ' ' };
                if next != Some('=') && prev != '=' && prev != '!' && prev != '<' && prev != '>' {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// `"a\"b"` -> `a"b`; `"a" + "b"` -> `ab`; anything else verbatim.
fn literal(raw: &str) -> String {
    let t = raw.trim();
    let parts = split_top_level(t, '+');
    if parts.len() > 1 && parts.iter().all(|p| p.trim().starts_with('"')) {
        return parts.iter().map(|p| literal(p)).collect();
    }
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        let mut out = String::new();
        let mut chars = t[1..t.len() - 1].chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(o) => out.push(o),
                    None => {}
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    t.to_string()
}

/// Comment-free logical lines: `\` continuations joined, ```` ``` ```` blocks
/// kept as one value, `\uXXXX` escapes decoded.
fn logical_lines(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('!') {
            continue;
        }
        let mut cur = t.to_string();
        if cur.ends_with("```") {
            cur.truncate(cur.len() - 3);
            let mut block: Vec<String> = Vec::new();
            for next in lines.by_ref() {
                if next.trim() == "```" {
                    break;
                }
                block.push(next.to_string());
            }
            cur.push_str(&block.join("\n"));
        } else {
            while cur.ends_with('\\') && !cur.ends_with("\\\\") {
                cur.pop();
                match lines.next() {
                    Some(next) => cur.push_str(next.trim()),
                    None => break,
                }
            }
        }
        out.push(decode_unicode(&cur));
    }
    out
}

fn decode_unicode(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '\\' && chars.get(i + 1) == Some(&'u') && i + 6 <= chars.len() {
            let hex: String = chars[i + 2..i + 6].iter().collect();
            {
                if let Some(c) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(c);
                    i += 6;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Splits at the first `=` outside `[...]`.
fn split_key_value(line: &str) -> Option<(String, String)> {
    let mut depth = 0i32;
    for (i, c) in line.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            '=' if depth <= 0 => return Some((line[..i].to_string(), line[i + 1..].to_string())),
            _ => {}
        }
    }
    None
}

/// `key[filter]` -> (`key`, `Some(filter)`).
fn split_filter(key: &str) -> (&str, Option<String>) {
    if key.ends_with(']') {
        if let Some(open) = key.find('[') {
            return (&key[..open], Some(key[open + 1..key.len() - 1].trim().to_string()));
        }
    }
    (key, None)
}

fn normalize_path(path: &str) -> String {
    let unified = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in unified.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// `server:\n  servlet:\n    context-path: /demo` -> `server.servlet.context-path=/demo`.
/// Only the first YAML document's scalars; lists are skipped.
pub fn flatten_yaml(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut stack: Vec<(usize, String)> = Vec::new();
    for line in text.lines() {
        if line.trim() == "---" {
            if !out.is_empty() {
                break;
            }
            continue;
        }
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('-') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        let Some((key, value)) = trimmed.split_once(':') else { continue };
        let key = key.trim().trim_matches('"').trim_matches('\'');
        while stack.last().is_some_and(|(i, _)| *i >= indent) {
            stack.pop();
        }
        let full = stack
            .iter()
            .map(|(_, k)| k.as_str())
            .chain(std::iter::once(key))
            .collect::<Vec<_>>()
            .join(".");
        let value = strip_yaml_comment(value.trim());
        if value.is_empty() {
            stack.push((indent, key.to_string()));
        } else {
            out.push((full, value.trim_matches('"').trim_matches('\'').to_string()));
        }
    }
    out
}

fn strip_yaml_comment(v: &str) -> &str {
    if v.starts_with('"') || v.starts_with('\'') {
        return v;
    }
    match v.find(" #") {
        Some(i) => v[..i].trim(),
        None => v,
    }
}

/// Every config file of the project, by directory.
#[derive(Debug, Clone, Default)]
pub struct RuleBook {
    /// `(directory, rules)`; `""` is the project root.
    pub configs: Vec<(String, Rules)>,
}

/// Config file names, in priority order within one directory.
pub const CONFIG_FILES: &[&str] = &[".apifox-helper.properties", ".apifox-uploader.config"];

impl RuleBook {
    /// `files`: project-relative path and text of each config file.
    pub fn load<F>(files: &[(String, String)], mut load: F) -> RuleBook
    where
        F: FnMut(&str) -> Option<String>,
    {
        let mut sorted: Vec<&(String, String)> = files.iter().collect();
        sorted.sort_by_key(|(path, _)| {
            let name = path.rsplit('/').next().unwrap_or(path);
            (
                dir_of(path).to_string(),
                CONFIG_FILES.iter().position(|c| *c == name).unwrap_or(usize::MAX),
            )
        });
        let mut configs: Vec<(String, Rules)> = Vec::new();
        for (path, text) in sorted {
            let dir = dir_of(path).to_string();
            let rules = Rules::parse(text, &dir, path, &mut load);
            match configs.iter_mut().find(|(d, _)| *d == dir) {
                Some((_, existing)) => existing.extend(&rules),
                None => configs.push((dir, rules)),
            }
        }
        RuleBook { configs }
    }

    pub fn is_empty(&self) -> bool {
        self.configs.is_empty()
    }

    /// Rules for a project-relative source path: nearest config first.
    pub fn for_path(&self, path: &str) -> Rules {
        let mut chain: Vec<&(String, Rules)> = self
            .configs
            .iter()
            .filter(|(dir, _)| dir.is_empty() || path == dir || path.starts_with(&format!("{dir}/")))
            .collect();
        chain.sort_by_key(|(dir, _)| std::cmp::Reverse(dir.len()));
        let mut out = Rules::default();
        for (_, rules) in chain {
            out.extend(rules);
        }
        out
    }

    /// Config files and skipped script rules, for the sync report.
    pub fn summary(&self) -> (usize, usize) {
        let files = self.configs.iter().map(|(_, r)| r.sources.len()).sum();
        let unsupported = self.configs.iter().map(|(_, r)| r.unsupported).sum();
        (files, unsupported)
    }
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(d, _)| d).unwrap_or("")
}

/// `{name: "Authorization", value: "", required: true}` (keys unquoted) -> JSON.
pub fn relaxed_json(text: &str) -> Option<serde_json::Value> {
    let mut out = String::new();
    let chars: Vec<char> = text.trim().chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;
    let mut expect_key = false;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                quote = Some('"');
                out.push(c);
                expect_key = false;
            }
            '\'' => {
                // single-quoted strings -> double-quoted
                let mut j = i + 1;
                let mut s = String::new();
                while j < chars.len() && chars[j] != '\'' {
                    if chars[j] == '"' {
                        s.push('\\');
                    }
                    s.push(chars[j]);
                    j += 1;
                }
                out.push('"');
                out.push_str(&s);
                out.push('"');
                i = j + 1;
                expect_key = false;
                continue;
            }
            '{' | ',' => {
                out.push(c);
                expect_key = true;
            }
            c if expect_key && (c.is_alphanumeric() || c == '_' || c == '$') => {
                let mut j = i;
                let mut key = String::new();
                while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_' || chars[j] == '$' || chars[j] == '-') {
                    key.push(chars[j]);
                    j += 1;
                }
                out.push('"');
                out.push_str(&key);
                out.push('"');
                i = j;
                expect_key = false;
                continue;
            }
            c => {
                if !c.is_whitespace() {
                    expect_key = false;
                }
                out.push(c);
            }
        }
        i += 1;
    }
    serde_json::from_str(&out).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ann(name: &str, args: &str) -> Ann {
        Ann { name: name.into(), args: args.into() }
    }

    fn parse(text: &str) -> Rules {
        Rules::parse(text, "", ".apifox-helper.properties", &mut |_| None)
    }

    #[test]
    fn reads_tags_annotations_filters_and_negation() {
        let rules = parse(
            "module=#module\n\
             folder.name=#folder\n\
             # comment\n\
             api.tags=@com.acme.common.security.annotation.RequiresPermissions\n\
             api.name=@com.acme.common.core.annotation.apitips.ApiOperation\n\
             api.status[#obsolete]=obsolete\n\
             method.additional.header[!@com.x.Public]={name: \"Authorization\",value: \"\",required:true}\n\
             param.ignore=groovy:it.type().name().startsWith(\"java.util.Map\")\n",
        );
        assert_eq!(rules.unsupported, 1);
        let mut tags = BTreeMap::new();
        tags.insert("folder".to_string(), "土地资源管理/耕地撂荒".to_string());
        let anns = vec![
            ann("ApiOperation", "\"查询列表\""),
            ann("RequiresPermissions", "value = {\"a:add\", \"a:edit\"}, logical = Logical.OR"),
        ];
        let imports = vec![
            "com.acme.common.security.annotation.RequiresPermissions".to_string(),
            "com.acme.common.core.annotation.apitips.ApiOperation".to_string(),
        ];
        let ctx = Ctx::new("list", &anns, &imports).tags(&tags);
        assert_eq!(rules.str("folder.name", &ctx).as_deref(), Some("土地资源管理/耕地撂荒"));
        assert_eq!(rules.str("module", &ctx), None);
        assert_eq!(rules.str("api.name", &ctx).as_deref(), Some("查询列表"));
        assert_eq!(rules.strs("api.tags", &ctx), vec!["a:add", "a:edit"]);
        assert_eq!(rules.str("api.status", &ctx), None);
        assert_eq!(rules.strs("method.additional.header", &ctx).len(), 1);
        assert!(!rules.bool("param.ignore", &ctx));

        let public = vec![ann("Public", "")];
        let ctx = Ctx::new("open", &public, &[]);
        assert!(rules.strs("method.additional.header", &ctx).is_empty());
    }

    #[test]
    fn wrong_import_does_not_match_and_attrs_need_to_exist() {
        let rules = parse("param.ignore=@io.swagger.annotations.ApiParam#hidden\nfield.ignore=log\n");
        let anns = vec![ann("ApiParam", "\"desc\"")];
        let imports = vec!["io.swagger.annotations.ApiParam".to_string()];
        assert!(!rules.bool("param.ignore", &Ctx::new("id", &anns, &imports)));
        let hidden = vec![ann("ApiParam", "value = \"x\", hidden = true")];
        assert!(rules.bool("param.ignore", &Ctx::new("id", &hidden, &imports)));
        let other = vec!["com.other.ApiParam".to_string()];
        assert!(!rules.bool("param.ignore", &Ctx::new("id", &hidden, &other)));
        assert!(rules.bool("field.ignore", &Ctx::new("log", &[], &[])));
        assert!(!rules.bool("field.ignore", &Ctx::new("name", &[], &[])));
    }

    #[test]
    fn properties_unicode_continuation_blocks_and_variables() {
        let rules = parse(
            "# \\u679A\\u4E3E\n\
             prefix=/api\n\
             class.prefix.path=${prefix}/v1\n\
             method.description=first \\\n  second\n\
             api.class.parse.before=groovy:```\n\
             def a = 1\n\
             ```\n\
             api.name=\\u540D\\u79F0\n",
        );
        let ctx = Ctx::new("x", &[], &[]);
        assert_eq!(rules.str("class.prefix.path", &ctx).as_deref(), Some("/api/v1"));
        assert_eq!(rules.str("method.description", &ctx).as_deref(), Some("first second"));
        assert_eq!(rules.str("api.name", &ctx).as_deref(), Some("名称"));
        assert_eq!(rules.unsupported, 1);
    }

    #[test]
    fn additional_spring_config_resolves_context_path() {
        let rules = Rules::parse(
            "properties.additional=${module_path}/src/main/resources/application.yml\n\
             class.prefix.path=${server.servlet.context-path}\n",
            "svc",
            "svc/.apifox-helper.properties",
            &mut |path: &str| {
                (path == "svc/src/main/resources/application.yml")
                    .then(|| "server:\n  port: 8080\n  servlet:\n    context-path: /demo # c\n".to_string())
            },
        );
        let ctx = Ctx::new("X", &[], &[]);
        assert_eq!(rules.str("class.prefix.path", &ctx).as_deref(), Some("/demo"));
    }

    #[test]
    fn class_filters_and_book_chain() {
        let book = RuleBook::load(
            &[
                (".apifox-helper.properties".into(), "enum.use.custom[com.x.UserType]=code\nmodule=root\n".into()),
                ("svc/.apifox-helper.properties".into(), "module=#module\n".into()),
            ],
            |_| None,
        );
        let rules = book.for_path("svc/src/main/java/A.java");
        let ctx = Ctx::new("UserType", &[], &[]).qualified("com.x.UserType".into());
        assert_eq!(rules.str("enum.use.custom", &ctx).as_deref(), Some("code"));
        let other = Ctx::new("Other", &[], &[]).qualified("com.x.Other".into());
        assert_eq!(rules.str("enum.use.custom", &other), None);
        // nearest config first: `#module` misses, then the root literal.
        assert_eq!(rules.str("module", &ctx).as_deref(), Some("root"));
        assert_eq!(book.summary(), (2, 0));
        assert!(book.for_path("other/A.java").has("enum.use.custom"));
        assert!(!book.for_path("other/A.java").has("folder.name"));
    }

    #[test]
    fn relaxed_json_objects() {
        let v = relaxed_json("{name: \"Authorization\",value: \"\",description: \"认证 Token\",required:true, example:''}").unwrap();
        assert_eq!(v["name"], "Authorization");
        assert_eq!(v["required"], true);
        assert_eq!(v["example"], "");
    }
}
