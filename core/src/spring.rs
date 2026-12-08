//! Spring MVC mapping: `JavaClass` -> `Endpoint` + JSON Schema.
//!
//! Only the annotations that change the HTTP contract are interpreted; the
//! scanner in `java` already turned the source text into classes/methods.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{json, Map, Value};

use crate::java::{
    ann_attr, ann_first_string, ann_string, split_top_level, Ann, EnumConst, JavaClass, JavaField, JavaFile,
    JavaMethod,
};
use crate::model::{ApiDoc, Endpoint, Field, Param, ParamIn, Response, Ty};
use crate::rules::{relaxed_json, Ctx, RuleBook, Rules};

const WRAPPERS: &[&str] = &[
    "Result",
    "R",
    "ApiResponse",
    "AjaxResult",
    "CommonResult",
    "ResponseResult",
    "ResponseEntity",
    "HttpEntity",
    "Response",
    "Res",
];

const PAGE_TYPES: &[&str] = &["Page", "IPage", "PageResult", "PageInfo", "PagedResult"];

const PRIMITIVE_REQUIRED: &[&str] = &["int", "long", "short", "byte", "double", "float", "boolean", "char"];

const SKIPPED_PARAMS: &[&str] = &[
    "HttpServletRequest",
    "HttpServletResponse",
    "ServletRequest",
    "ServletResponse",
    "HttpSession",
    "Model",
    "ModelMap",
    "BindingResult",
    "Errors",
    "Principal",
    "Locale",
    "InputStream",
    "OutputStream",
    "Reader",
    "Writer",
];

/// Every class of the project, by simple name: cross-module DTOs resolve.
pub struct TypeIndex<'a> {
    /// Canonical key (`Name` when unique, `pkg.Name` for duplicates).
    by_key: HashMap<String, &'a JavaClass>,
    by_simple: HashMap<String, Vec<&'a JavaClass>>,
}

impl<'a> TypeIndex<'a> {
    pub fn build(files: &'a [JavaFile]) -> Self {
        let refs: Vec<&JavaFile> = files.iter().collect();
        Self::build_refs(&refs)
    }

    pub fn build_refs(files: &[&'a JavaFile]) -> Self {
        let mut by_simple: HashMap<String, Vec<&JavaClass>> = HashMap::new();
        for file in files {
            for cls in &file.classes {
                by_simple.entry(cls.name.clone()).or_default().push(cls);
            }
        }
        let mut by_key: HashMap<String, &JavaClass> = HashMap::new();
        for (name, list) in &by_simple {
            for cls in list {
                let key = if list.len() == 1 {
                    name.clone()
                } else {
                    format!("{}.{}", cls.package, cls.name)
                };
                by_key.insert(key, *cls);
            }
        }
        Self { by_key, by_simple }
    }

    /// Resolves a simple type name from `ctx`'s imports / package first.
    fn resolve(&self, ctx: &JavaClass, simple: &str) -> Option<&'a JavaClass> {
        let list = self.by_simple.get(simple)?;
        if list.len() == 1 {
            return Some(list[0]);
        }
        for import in &ctx.imports {
            if import.ends_with(&format!(".{simple}")) {
                if let Some(cls) = self.by_key.get(import) {
                    return Some(*cls);
                }
            }
        }
        let same_package = format!("{}.{}", ctx.package, simple);
        if let Some(cls) = self.by_key.get(&same_package) {
            return Some(*cls);
        }
        list.first().copied()
    }

    /// The `$ref` key for a simple name, disambiguated by package when needed.
    fn key_for(&self, ctx: &JavaClass, simple: &str) -> Option<String> {
        let cls = self.resolve(ctx, simple)?;
        let unique = self.by_simple.get(&cls.name).map(|v| v.len() == 1).unwrap_or(true);
        Some(if unique {
            cls.name.clone()
        } else {
            format!("{}.{}", cls.package, cls.name)
        })
    }

    fn get(&self, key: &str) -> Option<&'a JavaClass> {
        self.by_key.get(key).copied()
    }
}

pub fn scan(files: &[JavaFile]) -> ApiDoc {
    let index = TypeIndex::build(files);
    let refs: Vec<&JavaFile> = files.iter().collect();
    scan_indexed(&index, &refs)
}

/// Endpoints come from `endpoint_files`; types may come from the whole project.
pub fn scan_indexed(index: &TypeIndex, endpoint_files: &[&JavaFile]) -> ApiDoc {
    scan_indexed_rules(index, endpoint_files, &RuleBook::default())
}

/// Like [`scan_indexed`], applying the Apifox Helper rules of each file's
/// module (`.apifox-helper.properties`).
pub fn scan_indexed_rules(index: &TypeIndex, endpoint_files: &[&JavaFile], book: &RuleBook) -> ApiDoc {
    let mut chains: Vec<Rules> = Vec::new();
    let mut chain_of: HashMap<String, usize> = HashMap::new();
    let mut endpoints: Vec<(Endpoint, usize)> = Vec::new();
    for file in endpoint_files {
        let dir = file.path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
        let ci = *chain_of.entry(dir).or_insert_with(|| {
            chains.push(book.for_path(&file.path));
            chains.len() - 1
        });
        let rules = &chains[ci];
        for cls in &file.classes {
            if cls.doc.tags.contains_key("ignore") || !is_controller(cls) {
                continue;
            }
            let cctx = class_ctx(cls);
            if rules.bool("ignore", &cctx) {
                continue;
            }
            let base = class_base_path(cls);
            let prefix = rules
                .str("class.prefix.path", &cctx)
                .map(|p| normalize_prefix(&p))
                .filter(|p| !p.is_empty());
            let format_url = rules.simple("auto.format.url").is_some_and(|v| v.trim() == "true");
            for m in &cls.methods {
                if m.doc.tags.contains_key("ignore") {
                    continue;
                }
                let mctx = method_ctx(cls, m);
                if rules.bool("ignore", &mctx) {
                    continue;
                }
                let default_verb = rules
                    .str("method.default.http.method", &mctx)
                    .map(|v| v.to_ascii_uppercase())
                    .unwrap_or_else(|| "GET".to_string());
                let mappings = method_mappings(&m.anns, &default_verb);
                if mappings.is_empty() {
                    continue;
                }
                let strategy = rules
                    .str("path.multi", &mctx)
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let module = rules
                    .str("module", &mctx)
                    .or_else(|| rules.str("module", &cctx))
                    .unwrap_or_default();
                for (method, subs) in mappings {
                    for sub in pick_paths(subs, &strategy) {
                        let mut path = join_path(&base, &sub);
                        if let Some(p) = &prefix {
                            path = join_path(p, &path);
                        }
                        if format_url {
                            path = format_url_path(&path);
                        }
                        for mut ep in build_endpoint(cls, m, &method, &path, index, rules) {
                            ep.source = file.path.clone();
                            ep.module = module.clone();
                            ep.prefixed = prefix.is_some();
                            endpoints.push((ep, ci));
                        }
                    }
                }
            }
        }
    }
    endpoints.sort_by(|a, b| a.0.path.cmp(&b.0.path).then(a.0.method.cmp(&b.0.method)));
    if chains.is_empty() {
        chains.push(Rules::default());
    }
    let (schemas, schema_extra) = collect_schemas(&endpoints, &chains, index);
    let mut doc = ApiDoc::new("API 文档");
    doc.endpoints = endpoints.into_iter().map(|(ep, _)| ep).collect();
    doc.schemas = schemas;
    doc.schema_extra = schema_extra;
    doc
}

fn qualified_name(cls: &JavaClass) -> String {
    if cls.package.is_empty() {
        cls.name.clone()
    } else {
        format!("{}.{}", cls.package, cls.name)
    }
}

fn class_ctx(cls: &JavaClass) -> Ctx<'_> {
    let mut ctx = Ctx::new(&cls.name, &cls.anns, &cls.imports)
        .tags(&cls.doc.tags)
        .qualified(qualified_name(cls));
    if cls.doc.deprecated {
        ctx = ctx.extra("deprecated", String::new());
    }
    ctx
}

fn method_ctx<'a>(cls: &'a JavaClass, m: &'a JavaMethod) -> Ctx<'a> {
    let mut ctx = Ctx::new(&m.name, &m.anns, &cls.imports).tags(&m.doc.tags);
    if m.doc.deprecated {
        ctx = ctx.extra("deprecated", String::new());
    }
    if !m.doc.ret.is_empty() {
        ctx = ctx.extra("return", m.doc.ret.clone());
    }
    ctx
}

/// `/demo/` -> `/demo`, `demo` -> `/demo`, `/` -> ``.
fn normalize_prefix(prefix: &str) -> String {
    let p = prefix.trim().trim_matches('"').trim_matches('\'');
    let p = p.trim_end_matches('/');
    if p.is_empty() {
        String::new()
    } else if p.starts_with('/') {
        p.to_string()
    } else {
        format!("/{p}")
    }
}

/// `auto.format.url`: leading `/`, characters outside `[a-zA-Z0-9-/_:.{}?=!]` -> `/`.
fn format_url_path(path: &str) -> String {
    let mut out: String = path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-/_:.{}?=!".contains(c) {
                c
            } else {
                '/'
            }
        })
        .collect();
    while out.contains("//") {
        out = out.replace("//", "/");
    }
    if !out.starts_with('/') {
        out.insert(0, '/');
    }
    out
}

/// `path.multi`: first (default) / last / longest / shortest / all.
fn pick_paths(mut paths: Vec<String>, strategy: &str) -> Vec<String> {
    if paths.is_empty() {
        return vec![String::new()];
    }
    match strategy {
        "all" => paths,
        "last" => vec![paths.pop().unwrap_or_default()],
        "longest" => vec![paths.iter().max_by_key(|p| p.len()).cloned().unwrap_or_default()],
        "shortest" => vec![paths.iter().min_by_key(|p| p.len()).cloned().unwrap_or_default()],
        _ => vec![paths.swap_remove(0)],
    }
}

/// 1-based lines of the handler methods (`@GetMapping` …) of a parsed file,
/// for editor gutter buttons. Javadoc `@ignore` handlers are left out.
pub fn handler_lines(file: &JavaFile) -> Vec<u32> {
    let mut out = Vec::new();
    for cls in &file.classes {
        if cls.doc.tags.contains_key("ignore") || !is_controller(cls) {
            continue;
        }
        for m in &cls.methods {
            if !m.doc.tags.contains_key("ignore") && !method_mappings(&m.anns, "GET").is_empty() {
                out.push(m.line);
            }
        }
    }
    out
}

fn is_controller(cls: &JavaClass) -> bool {
    cls.anns.iter().any(|a| {
        matches!(
            a.name.as_str(),
            "RestController" | "Controller" | "RequestMapping" | "Path" | "FeignClient"
        )
    })
}

fn class_base_path(cls: &JavaClass) -> String {
    for a in &cls.anns {
        if a.name == "FeignClient" {
            return ann_string(&a.args, "path").unwrap_or_default();
        }
        if a.name == "RequestMapping" || a.name == "Path" {
            if let Some(p) = ann_first_string(a) {
                return p;
            }
        }
    }
    String::new()
}

/// `(HTTP method, sub paths)` pairs declared by a handler's annotations.
fn method_mappings(anns: &[Ann], default_verb: &str) -> Vec<(String, Vec<String>)> {
    // JAX-RS keeps the path in a separate `@Path`, Feign/Spring in the verb.
    let jaxrs_path = anns
        .iter()
        .find(|a| a.name == "Path")
        .and_then(ann_first_string)
        .unwrap_or_default();
    let mut out = Vec::new();
    for a in anns {
        let spring_verb = match a.name.as_str() {
            "GetMapping" => Some("GET"),
            "PostMapping" => Some("POST"),
            "PutMapping" => Some("PUT"),
            "DeleteMapping" => Some("DELETE"),
            "PatchMapping" => Some("PATCH"),
            _ => None,
        };
        if let Some(v) = spring_verb {
            out.push((v.to_string(), mapping_paths(a)));
            continue;
        }
        let jaxrs_verb = match a.name.as_str() {
            "GET" => Some("GET"),
            "POST" => Some("POST"),
            "PUT" => Some("PUT"),
            "DELETE" => Some("DELETE"),
            "PATCH" => Some("PATCH"),
            "HEAD" => Some("HEAD"),
            "OPTIONS" => Some("OPTIONS"),
            _ => None,
        };
        if let Some(v) = jaxrs_verb {
            out.push((v.to_string(), vec![jaxrs_path.clone()]));
            continue;
        }
        if a.name == "RequestMapping" {
            let paths = mapping_paths(a);
            let verbs = explicit_verbs(a);
            if verbs.is_empty() {
                out.push((default_verb.to_string(), paths));
            } else {
                for v in verbs {
                    out.push((v, paths.clone()));
                }
            }
        }
    }
    out
}

/// String paths of a mapping annotation: `"/a"`, `{"/a", "/b"}`,
/// `value = …` / `path = …`. Falls back to the first string literal.
fn mapping_paths(a: &Ann) -> Vec<String> {
    let raw = ann_attr(&a.args, "value").or_else(|| ann_attr(&a.args, "path")).or_else(|| {
        let t = a.args.trim();
        (!t.is_empty() && (t.starts_with('"') || t.starts_with('{'))).then(|| t.to_string())
    });
    if let Some(raw) = raw {
        let t = raw.trim();
        let items: Vec<String> = match t.strip_prefix('{').and_then(|x| x.strip_suffix('}')) {
            Some(inner) => split_top_level(inner, ','),
            None => vec![t.to_string()],
        };
        let paths: Vec<String> = items
            .iter()
            .map(|i| i.trim())
            .filter(|i| i.len() >= 2 && i.starts_with('"') && i.ends_with('"'))
            .map(|i| i[1..i.len() - 1].to_string())
            .collect();
        if !paths.is_empty() {
            return paths;
        }
    }
    vec![ann_first_string(a).unwrap_or_default()]
}

fn explicit_verbs(ann: &Ann) -> Vec<String> {
    const VERBS: &[&str] = &["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE"];
    let Some(raw) = ann_attr(&ann.args, "method") else {
        return Vec::new();
    };
    let inner = raw.trim().trim_start_matches('{').trim_end_matches('}');
    let mut out = Vec::new();
    for part in split_top_level(inner, ',') {
        let verb = part.trim().rsplit('.').next().unwrap_or("").trim().to_uppercase();
        if VERBS.contains(&verb.as_str()) && !out.contains(&verb) {
            out.push(verb);
        }
    }
    out
}

fn build_endpoint(
    cls: &JavaClass,
    m: &JavaMethod,
    method: &str,
    path: &str,
    index: &TypeIndex,
    rules: &Rules,
) -> Vec<Endpoint> {
    let mut params = Vec::new();
    let mut body: Option<(String, Ty)> = None;
    let mctx = method_ctx(cls, m);
    let read_method = matches!(method, "GET" | "DELETE" | "HEAD" | "OPTIONS");
    // Parameters a rule ignored or placed (`param.ignore` / `param.type`).
    let mut ruled: Vec<&str> = Vec::new();
    let mut form: Vec<Field> = Vec::new();

    for p in &m.params {
        let base = base_type(&p.ty);
        if SKIPPED_PARAMS.contains(&base.as_str()) {
            continue;
        }
        let pctx = Ctx::new(&p.name, &p.anns, &cls.imports);
        if rules.bool("param.ignore", &pctx) {
            ruled.push(&p.name);
            continue;
        }
        if let Some(a) = p.anns.iter().find(|a| a.name == "RequestBody") {
            let _ = a;
            body = Some(("application/json".into(), parse_ty_r(&p.ty, index, cls, true, rules)));
            continue;
        }
        if p.anns.iter().any(|a| a.name == "RequestPart") {
            let mut fields = Vec::new();
            fields.push(Field::new(p.name.clone(), Ty::Binary, true, ""));
            body = Some(("multipart/form-data".into(), Ty::Object(fields)));
            continue;
        }
        if base == "MultipartFile" || base == "Part" {
            let mut fields = Vec::new();
            fields.push(Field::new(p.name.clone(), Ty::Binary, true, ""));
            body = Some(("multipart/form-data".into(), Ty::Object(fields)));
            continue;
        }

        // `param.type` (body/form/query) only where the annotations leave the
        // binding open, like the official plugin.
        let bound = p.anns.iter().any(|a| {
            matches!(
                a.name.as_str(),
                "PathVariable" | "PathParam" | "RequestHeader" | "HeaderParam" | "CookieValue" | "CookieParam"
            )
        });
        let request_param = p.anns.iter().any(|a| matches!(a.name.as_str(), "RequestParam" | "QueryParam"));
        let http_type = if bound || (request_param && method == "GET") {
            None
        } else {
            rules.str("param.type", &pctx).map(|t| t.to_ascii_lowercase())
        };
        match http_type.as_deref() {
            Some("body") => {
                ruled.push(&p.name);
                body = Some(("application/json".into(), parse_ty_r(&p.ty, index, cls, true, rules)));
                continue;
            }
            Some("form") => {
                ruled.push(&p.name);
                let name = p
                    .anns
                    .iter()
                    .find(|a| matches!(a.name.as_str(), "RequestParam" | "QueryParam"))
                    .and_then(ann_name)
                    .unwrap_or_else(|| p.name.clone());
                let mut description = m.doc.params.get(&p.name).cloned().unwrap_or_default();
                append_lines(&mut description, &rules.strs("param.description", &pctx));
                let mut field = Field::new(
                    name,
                    parse_ty_r(&p.ty, index, cls, false, rules),
                    rules.bool("param.required", &pctx),
                    description,
                );
                field.default = rules.str("param.defaultValue", &pctx);
                form.push(field);
                continue;
            }
            Some("query") => ruled.push(&p.name),
            _ => {}
        }

        let (location, ann, name) = if let Some(a) = p.anns.iter().find(|a| a.name == "PathVariable") {
            (ParamIn::Path, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else if let Some(a) = p.anns.iter().find(|a| a.name == "PathParam") {
            (ParamIn::Path, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else if let Some(a) = p.anns.iter().find(|a| a.name == "RequestParam") {
            (ParamIn::Query, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else if let Some(a) = p.anns.iter().find(|a| a.name == "QueryParam") {
            (ParamIn::Query, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else if let Some(a) = p.anns.iter().find(|a| a.name == "RequestHeader") {
            (ParamIn::Header, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else if let Some(a) = p.anns.iter().find(|a| a.name == "HeaderParam") {
            (ParamIn::Header, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else if let Some(a) = p.anns.iter().find(|a| a.name == "CookieValue") {
            (ParamIn::Cookie, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else if let Some(a) = p.anns.iter().find(|a| a.name == "CookieParam") {
            (ParamIn::Cookie, Some(a), ann_name(a).unwrap_or_else(|| p.name.clone()))
        } else {
            let simple = is_simple(&p.ty, index, cls);
            if simple || read_method || http_type.as_deref() == Some("query") {
                (ParamIn::Query, None, p.name.clone())
            } else {
                body = Some(("application/json".into(), parse_ty_r(&p.ty, index, cls, true, rules)));
                continue;
            }
        };

        let swagger = p
            .anns
            .iter()
            .find(|a| matches!(a.name.as_str(), "Parameter" | "ApiParam"));
        if let Some(s) = swagger {
            if s.args.contains("hidden = true") || s.args.contains("hidden=true") {
                continue;
            }
        }
        let default = rules
            .str("param.defaultValue", &pctx)
            .or_else(|| ann.and_then(|a| ann_string(&a.args, "defaultValue")))
            .or_else(|| {
                p.anns
                    .iter()
                    .find(|a| a.name == "DefaultValue")
                    .and_then(ann_first_string)
            })
            .filter(|v| !v.is_empty());
        let required = if location == ParamIn::Path || rules.bool("param.required", &pctx) {
            true
        } else if default.is_some() {
            false
        } else if let Some(s) = swagger {
            attr_bool(&s.args, "required").unwrap_or(true)
        } else {
            ann.and_then(|a| attr_bool(&a.args, "required")).unwrap_or(true)
        };
        let mut description = swagger
            .and_then(|s| ann_string(&s.args, "description").or_else(|| ann_string(&s.args, "value")))
            .or_else(|| m.doc.params.get(&name).cloned())
            .unwrap_or_default();
        append_lines(&mut description, &rules.strs("param.description", &pctx));
        params.push(Param {
            name,
            location,
            required,
            description,
            ty: parse_ty_r(&p.ty, index, cls, false, rules),
            default,
        });
    }

    if body.is_none() && !form.is_empty() {
        let media = rules
            .simple("method.defaultContentType")
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "application/x-www-form-urlencoded".to_string());
        let ty = if form.len() == 1 && matches!(form[0].ty, Ty::Ref(_)) {
            form.remove(0).ty
        } else {
            Ty::Object(form)
        };
        body = Some((media, ty));
    }

    if body.is_none() && !read_method {
        // No @RequestBody: Spring binds a single complex parameter from the body.
        if let Some(p) = m.params.iter().find(|p| {
            !ruled.contains(&p.name.as_str())
                && is_complex(&p.ty, index, cls)
                && !SKIPPED_PARAMS.contains(&base_type(&p.ty).as_str())
                && p.anns.iter().all(|a| {
                    !matches!(
                        a.name.as_str(),
                        "RequestParam" | "PathVariable" | "RequestHeader" | "RequestPart"
                    )
                })
        }) {
            body = Some(("application/json".into(), parse_ty_r(&p.ty, index, cls, true, rules)));
        }
    }

    // `method.additional.header` / `method.additional.param`.
    for (key, location) in [
        ("method.additional.header", ParamIn::Header),
        ("method.additional.param", ParamIn::Query),
    ] {
        for raw in rules.strs(key, &mctx) {
            let Some(v) = relaxed_json(&raw) else { continue };
            let Some(name) = v.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()) else {
                continue;
            };
            if params.iter().any(|p: &Param| p.name == name && p.location == location) {
                continue;
            }
            let text = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
            let description = if text("description").is_empty() { text("desc") } else { text("description") };
            params.push(Param {
                name: name.to_string(),
                location,
                required: v.get("required").and_then(Value::as_bool).unwrap_or(false),
                description,
                ty: Ty::String,
                default: Some(text("value")).filter(|d| !d.is_empty()),
            });
        }
    }

    // `method.return`: the real response type (`@response List<UserVO>`).
    let declared_return = rules
        .str("method.return", &mctx)
        .map(|r| first_type_token(&clean_links(&r)))
        .filter(|r| !r.is_empty());
    let return_type = match declared_return {
        Some(raw) => Some(parse_ty_r(&raw, index, cls, true, rules)),
        None if base_type(&m.ret) == "void" => None,
        None => Some(parse_ty_r(&m.ret, index, cls, true, rules)),
    };
    let media = rules
        .str("method.return.body.type", &mctx)
        .and_then(|t| body_media(&t))
        .unwrap_or_else(|| response_media(&m.anns, &cls.anns, return_type.as_ref()));
    let mut declared = api_response_entries(&m.anns);
    if !declared.iter().any(|(code, _)| code.starts_with('2')) {
        declared.insert(0, ("200".to_string(), String::new()));
    }
    let responses = declared
        .into_iter()
        .map(|(code, description)| {
            if code.starts_with('2') {
                Response {
                    description: if description.is_empty() {
                        m.doc.ret.clone()
                    } else {
                        description
                    },
                    media: media.clone(),
                    ty: return_type.clone(),
                    code,
                }
            } else {
                // An error entry without a declared body: description only.
                Response {
                    code,
                    description: "No Content".into(),
                    media: media.clone(),
                    ty: None,
                }
            }
        })
        .collect();

    let summary = rules
        .str("api.name", &mctx)
        .or_else(|| operation_summary(&m.anns).filter(|s| !s.is_empty()))
        .or_else(|| (!m.doc.summary.is_empty()).then(|| m.doc.summary.clone()))
        .unwrap_or_else(|| m.name.clone());
    let mut description = operation_description(&m.anns)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| m.doc.description.clone());
    append_lines(&mut description, &rules.strs("method.description", &mctx));
    if !m.doc.ret.is_empty() {
        if !description.is_empty() {
            description.push_str("\n\n");
        }
        description.push_str("返回：");
        description.push_str(&m.doc.ret);
    }

    // Folder / tags / status only when the module has rules configured, so
    // projects without `.apifox-helper.properties` export exactly as before.
    let (folder, tags, status) = if rules.is_empty() {
        (None, None, None)
    } else {
        let cctx = class_ctx(cls);
        let folder = rules
            .str("folder.name", &mctx)
            .or_else(|| rules.str("folder.name", &cctx))
            .unwrap_or_else(|| default_folder(cls));
        let delimiter = rules.simple("api.tags.delimiter").filter(|d| !d.is_empty()).unwrap_or_else(|| ",".into());
        let mut tags: Vec<String> = Vec::new();
        for value in rules.strs("api.tags", &mctx) {
            for tag in value.split(delimiter.as_str()) {
                let tag = tag.trim();
                if !tag.is_empty() && !tags.iter().any(|t| t == tag) {
                    tags.push(tag.to_string());
                }
            }
        }
        (Some(folder), Some(tags), rules.str("api.status", &mctx))
    };

    let operation_id = format!("{}_{}", lower_first(&cls.name), m.name);
    vec![Endpoint {
        method: method.to_string(),
        path: path.to_string(),
        tag: m
            .doc
            .tags
            .get("module")
            .or_else(|| cls.doc.tags.get("module"))
            .cloned()
            .or_else(|| class_tag_name(cls))
            .unwrap_or_else(|| cls.name.clone()),
        summary,
        description,
        operation_id,
        params,
        body,
        responses,
        deprecated: m.doc.deprecated
            || m.anns.iter().any(|a| a.name == "Deprecated")
            || m.anns.iter().any(|a| {
                a.name == "Operation"
                    && (a.args.contains("deprecated = true") || a.args.contains("deprecated=true"))
            }),
        line: m.line,
        source: String::new(),
        module: String::new(),
        folder,
        tags,
        status,
        prefixed: false,
    }]
}

/// Official default folder: the controller's Javadoc title, else its name.
fn default_folder(cls: &JavaClass) -> String {
    if cls.doc.summary.trim().is_empty() {
        cls.name.clone()
    } else {
        cls.doc.summary.trim().to_string()
    }
}

fn append_lines(text: &mut String, extra: &[String]) {
    for line in extra {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(line);
    }
}

/// `{@link com.x.UserVO}` -> `com.x.UserVO` (member part dropped).
fn clean_links(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("{@link") {
        out.push_str(&rest[..start]);
        let after = &rest[start..];
        let Some(end) = after.find('}') else {
            out.push_str(after);
            return out;
        };
        let inner = after[1..end]
            .trim_start_matches("@linkplain")
            .trim_start_matches("@link")
            .trim();
        let target = inner.split_whitespace().next().unwrap_or("");
        out.push_str(target.split('#').next().unwrap_or(""));
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// `List<UserVO> 用户列表` -> `List<UserVO>`: the type is the first token
/// outside angle brackets.
fn first_type_token(text: &str) -> String {
    let mut depth = 0i32;
    for (i, c) in text.trim().char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            c if c.is_whitespace() && depth <= 0 => return text.trim()[..i].to_string(),
            _ => {}
        }
    }
    text.trim().to_string()
}

/// `method.return.body.type` -> media type.
fn body_media(kind: &str) -> Option<String> {
    let media = match kind.trim().to_ascii_lowercase().as_str() {
        "raw" => "text/plain",
        "json" => "application/json",
        "xml" => "application/xml",
        "html" => "text/html",
        "binary" => "application/octet-stream",
        "msgpack" => "application/x-msgpack",
        "eventstream" | "event-stream" => "text/event-stream",
        _ => return None,
    };
    Some(media.to_string())
}

/// Swagger 3 `@Tag(name = …)` / Swagger 2 `@Api(tags = {…})`.
fn class_tag_name(cls: &JavaClass) -> Option<String> {
    for a in &cls.anns {
        match a.name.as_str() {
            "Tag" => {
                if let Some(name) = ann_string(&a.args, "name") {
                    if !name.is_empty() {
                        return Some(name);
                    }
                }
            }
            "Api" => {
                if let Some(name) = ann_first_string(a) {
                    if !name.is_empty() {
                        return Some(name);
                    }
                }
            }
            _ => {}
        }
    }
    None
}
fn operation_summary(anns: &[Ann]) -> Option<String> {
    for a in anns {
        match a.name.as_str() {
            "Operation" => {
                if let Some(s) = ann_string(&a.args, "summary") {
                    return Some(s);
                }
            }
            "ApiOperation" => {
                if let Some(s) = ann_string(&a.args, "value") {
                    return Some(s);
                }
            }
            _ => {}
        }
    }
    None
}

fn operation_description(anns: &[Ann]) -> Option<String> {
    for a in anns {
        match a.name.as_str() {
            "Operation" => {
                if let Some(s) = ann_string(&a.args, "description") {
                    return Some(s);
                }
            }
            "ApiOperation" => {
                if let Some(s) = ann_string(&a.args, "notes") {
                    return Some(s);
                }
            }
            _ => {}
        }
    }
    None
}

fn schema_example(anns: &[Ann]) -> Option<String> {
    for ann in anns {
        if matches!(
            ann.name.as_str(),
            "Schema" | "ApiModelProperty" | "ApiParam" | "Parameter"
        ) {
            if let Some(value) = ann_string(&ann.args, "example") {
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
    }
    None
}
/// `@ApiResponse(code = 401, message = "…")` and Swagger 3
/// `@ApiResponse(responseCode = "401", description = "…")`.
fn api_response_entries(anns: &[Ann]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for ann in anns {
        match ann.name.as_str() {
            "ApiResponse" => {
                if let Some(entry) = parse_api_response(&ann.args) {
                    out.push(entry);
                }
            }
            "ApiResponses" => {
                let mut rest = ann.args.as_str();
                while let Some(pos) = rest.find("@ApiResponse") {
                    rest = &rest[pos + "@ApiResponse".len()..];
                    let Some(open) = rest.find('(') else { break };
                    let body = &rest[open + 1..];
                    let Some(end) = closing_paren(body) else { break };
                    if let Some(entry) = parse_api_response(&body[..end]) {
                        out.push(entry);
                    }
                    rest = &body[end..];
                }
            }
            _ => {}
        }
    }
    out
}

fn parse_api_response(args: &str) -> Option<(String, String)> {
    let code = ann_string(args, "responseCode")
        .or_else(|| ann_attr(args, "code").map(|v| v.trim().trim_matches('"').to_string()))
        .unwrap_or_else(|| "200".to_string());
    let description = ann_string(args, "description")
        .or_else(|| ann_string(args, "message"))
        .unwrap_or_default();
    Some((code, description))
}

fn closing_paren(text: &str) -> Option<usize> {
    let mut depth = 1i32;
    let mut quote: Option<char> = None;
    for (i, c) in text.char_indices() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => quote = Some(c),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn response_media(anns: &[Ann], class_anns: &[Ann], ret: Option<&Ty>) -> String {
    let joined = anns
        .iter()
        .chain(class_anns.iter())
        .map(|a| a.args.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    for (needle, media) in [
        ("application/xml", "application/xml"),
        ("APPLICATION_XML", "application/xml"),
        ("TEXT_XML", "application/xml"),
        ("text/plain", "text/plain"),
        ("TEXT_PLAIN", "text/plain"),
        ("text/html", "text/html"),
        ("octet-stream", "application/octet-stream"),
    ] {
        if joined.contains(needle) {
            return media.to_string();
        }
    }
    if matches!(ret, Some(Ty::Binary)) {
        return "application/octet-stream".to_string();
    }
    "application/json".to_string()
}

/// `@PathParam("id")`: a positional string only when no `key = value` is present.
fn positional_string(a: &Ann) -> Option<String> {
    if a.args.contains('=') {
        None
    } else {
        ann_first_string(a)
    }
}
fn ann_name(a: &Ann) -> Option<String> {
    ann_string(&a.args, "value")
        .or_else(|| ann_string(&a.args, "name"))
        .or_else(|| positional_string(a))
}

/// Very small annotation-argument reader; enough for `value=`, `path=`,
/// `required=false`, `defaultValue="1"`.
fn attr_bool(args: &str, key: &str) -> Option<bool> {
    ann_attr(args, key).map(|v| v.trim() == "true")
}

fn join_path(base: &str, sub: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for p in [base, sub] {
        for seg in p.split('/') {
            if !seg.is_empty() {
                parts.push(seg);
            }
        }
    }
    if parts.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", parts.join("/"))
    }
}

fn lower_first(s: &str) -> String {
    let mut it = s.chars();
    match it.next() {
        Some(c) => c.to_lowercase().collect::<String>() + it.as_str(),
        None => String::new(),
    }
}

/// `Result<UserDto>` -> `UserDto`, `List<Long>` -> `List<Long>`.
pub fn unwrap_wrapper(raw: &str) -> String {
    let base = base_type(raw);
    if WRAPPERS.contains(&base.as_str()) {
        if let Some(inner) = generic_args(raw).first() {
            return inner.clone();
        }
    }
    raw.trim().to_string()
}

fn base_type(raw: &str) -> String {
    let t = raw.trim();
    let t = t.split('<').next().unwrap_or(t);
    t.rsplit('.').next().unwrap_or(t).trim().to_string()
}

pub fn generic_args(raw: &str) -> Vec<String> {
    let Some(open) = raw.find('<') else { return Vec::new() };
    let Some(close) = raw.rfind('>') else { return Vec::new() };
    if close <= open {
        return Vec::new();
    }
    split_top_level(&raw[open + 1..close], ',')
}

fn is_simple(raw: &str, index: &TypeIndex, ctx: &JavaClass) -> bool {
    let base = base_type(raw);
    if index.resolve(ctx, &base).is_some() {
        return false;
    }
    !matches!(
        base.as_str(),
        "List" | "Set" | "Collection" | "Map" | "HashMap" | "Object" | "T" | "?"
    )
}

fn is_complex(raw: &str, index: &TypeIndex, ctx: &JavaClass) -> bool {
    !is_simple(raw, index, ctx)
}

/// Resolves a Java type expression into the schema model.
pub fn parse_ty(raw: &str, index: &TypeIndex, ctx: &JavaClass, unwrap: bool) -> Ty {
    parse_ty_r(raw, index, ctx, unwrap, &Rules::default())
}

/// [`parse_ty`] honouring `json.rule.convert[From]=To`.
pub fn parse_ty_r(raw: &str, index: &TypeIndex, ctx: &JavaClass, unwrap: bool, rules: &Rules) -> Ty {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ty::Any;
    }
    if let Some(to) = converted(raw, ctx, rules) {
        return parse_ty_r(&to, index, ctx, unwrap, &Rules::default());
    }
    if unwrap {
        let inner = unwrap_wrapper(raw);
        if inner != raw {
            return parse_ty_r(&inner, index, ctx, false, rules);
        }
    }
    if let Some(stripped) = raw.strip_suffix("[]") {
        return Ty::Array(Box::new(parse_ty_r(stripped, index, ctx, false, rules)));
    }
    let parse_ty = |raw: &str, index: &TypeIndex, ctx: &JavaClass, unwrap: bool| parse_ty_r(raw, index, ctx, unwrap, rules);
    let base = base_type(raw);
    let args = generic_args(raw);
    match base.as_str() {
        "String" | "CharSequence" | "char" | "Character" | "UUID" => Ty::String,
        "int" | "Integer" | "short" | "Short" | "byte" | "Byte" | "BigInteger" => Ty::Integer,
        "long" | "Long" => Ty::Long,
        "double" | "Double" | "float" | "Float" | "BigDecimal" | "Number" => Ty::Number,
        "boolean" | "Boolean" => Ty::Boolean,
        "MultipartFile" | "File" | "Path" | "Resource" | "InputStream" => Ty::Binary,
        "List" | "Set" | "Collection" | "Iterable" | "Queue" | "Deque" | "Stream" | "ArrayList"
        | "LinkedList" | "HashSet" => match args.first() {
            Some(a) => Ty::Array(Box::new(parse_ty(a, index, ctx, false))),
            None => Ty::Array(Box::new(Ty::Any)),
        },
        "Optional" => match args.first() {
            Some(a) => parse_ty(a, index, ctx, false),
            None => Ty::Any,
        },
        b if PAGE_TYPES.contains(&b) => {
            let item = args
                .first()
                .map(|a| parse_ty(a, index, ctx, false))
                .unwrap_or(Ty::Any);
            Ty::Object(vec![
                Field::new("records", Ty::Array(Box::new(item)), true, "当前页数据"),
                Field::new("total", Ty::Long, true, "总条数"),
                Field::new("size", Ty::Long, false, "每页条数"),
                Field::new("current", Ty::Long, false, "当前页"),
                Field::new("pages", Ty::Long, false, "总页数"),
            ])
        }
        "Map" | "HashMap" | "JSONObject" | "Object" | "T" | "?" => Ty::Any,
        b if index.resolve(ctx, b).is_some() => Ty::Ref(
            index.key_for(ctx, b).unwrap_or_else(|| b.to_string()),
        ),
        _ => Ty::Any,
    }
}

/// `json.rule.convert`: the replacement type for `raw`, if a rule names it.
fn converted(raw: &str, ctx: &JavaClass, rules: &Rules) -> Option<String> {
    if rules.is_empty() || !rules.has("json.rule.convert") {
        return None;
    }
    let head = raw.split('<').next().unwrap_or(raw).trim();
    let simple = head.rsplit('.').next().unwrap_or(head);
    for (from, to) in rules.converts() {
        if from.contains('<') {
            continue;
        }
        let from_simple = from.rsplit('.').next().unwrap_or(&from);
        if from_simple != simple {
            continue;
        }
        let same = head == from
            || !from.contains('.')
            || match ctx.imports.iter().find(|i| i.rsplit('.').next() == Some(simple)) {
                Some(import) => import == &from,
                None => !head.contains('.'),
            };
        let to_simple = to.rsplit('.').next().unwrap_or(&to);
        if same && to_simple != simple {
            return Some(to);
        }
    }
    None
}

type SchemaExtra = BTreeMap<String, Map<String, Value>>;

fn collect_schemas(
    endpoints: &[(Endpoint, usize)],
    chains: &[Rules],
    index: &TypeIndex,
) -> (BTreeMap<String, Ty>, SchemaExtra) {
    let mut schemas = BTreeMap::new();
    let mut extra: SchemaExtra = BTreeMap::new();
    let mut queue: Vec<(String, usize)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for (ep, ci) in endpoints {
        let mut refs = Vec::new();
        for p in &ep.params {
            collect_refs(&p.ty, &mut refs);
        }
        if let Some((_, ty)) = &ep.body {
            collect_refs(ty, &mut refs);
        }
        for response in &ep.responses {
            if let Some(ty) = &response.ty {
                collect_refs(ty, &mut refs);
            }
        }
        queue.extend(refs.into_iter().map(|r| (r, *ci)));
    }
    while let Some((name, ci)) = queue.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(cls) = index.get(&name) else { continue };
        let rules = &chains[ci.min(chains.len() - 1)];
        let mut refs = Vec::new();
        let ty = class_schema(cls, index, &mut refs, &mut Vec::new(), rules);
        queue.extend(refs.into_iter().map(|r| (r, ci)));
        if !rules.is_empty() {
            if let Some(d) = rules.str("json.rule.class.description", &class_ctx(cls)) {
                let mut map = Map::new();
                map.insert("description".into(), json!(d));
                extra.insert(name.clone(), map);
            }
        }
        schemas.insert(name, ty);
    }
    (schemas, extra)
}

fn collect_refs(ty: &Ty, out: &mut Vec<String>) {
    match ty {
        Ty::Ref(n) => out.push(n.clone()),
        Ty::Array(inner) => collect_refs(inner, out),
        Ty::Object(fields) => {
            for f in fields {
                collect_refs(&f.ty, out);
            }
        }
        _ => {}
    }
}

fn class_schema(
    cls: &JavaClass,
    index: &TypeIndex,
    queue: &mut Vec<String>,
    path: &mut Vec<String>,
    rules: &Rules,
) -> Ty {
    if !cls.enum_values.is_empty() {
        if !rules.is_empty() {
            // `json.rule.enum.convert[UserType]=~#type`
            if let Some(v) = rules.str("json.rule.enum.convert", &class_ctx(cls)) {
                let field = v.trim().trim_start_matches('~').trim_start_matches('#').trim();
                if let Some(ty) = enum_values_by_field(cls, field, index) {
                    return ty;
                }
            }
        }
        return Ty::Enum(cls.enum_values.clone());
    }
    if path.iter().any(|n| n == &cls.name) {
        return Ty::Object(Vec::new());
    }
    path.push(cls.name.clone());
    // Superclass fields come first, like the reference implementation.
    let mut fields: Vec<Field> = Vec::new();
    for base in &cls.bases {
        let Some(key) = index.key_for(cls, base) else { continue };
        let Some(base_cls) = index.get(&key) else { continue };
        if let Ty::Object(base_fields) = class_schema(base_cls, index, queue, path, rules) {
            for f in base_fields {
                if !fields.iter().any(|x| x.name == f.name) {
                    fields.push(f);
                }
            }
        }
    }
    let mut own: Vec<(Option<f64>, Field)> = Vec::new();
    for f in &cls.fields {
        if is_hidden(f) {
            continue;
        }
        let fctx = Ctx::new(&f.name, &f.anns, &cls.imports).tags(&f.tags);
        if rules.bool("field.ignore", &fctx) {
            continue;
        }
        let name = rules.str("field.name", &fctx).unwrap_or_else(|| field_name(f));
        if fields.iter().any(|x| x.name == name) || own.iter().any(|(_, x)| x.name == name) {
            continue;
        }
        let mut ty = parse_ty_r(&f.ty, index, cls, false, rules);
        if !rules.is_empty() {
            if let Some(values) = see_enum(f, &ty, cls, index, rules) {
                ty = values;
            }
        }
        collect_refs(&ty, queue);
        let required = (!PRIMITIVE_REQUIRED.contains(&base_type(&f.ty).as_str())
            && f.anns.iter().any(|a| {
                matches!(
                    a.name.as_str(),
                    "NotNull" | "NotBlank" | "NotEmpty" | "NonNull"
                )
            }))
            || rules.bool("field.required", &fctx);
        let mut description = if f.doc.is_empty() {
            schema_description(&f.anns).unwrap_or_default()
        } else {
            f.doc.clone()
        };
        append_lines(&mut description, &rules.strs("field.description", &fctx));
        let mut field = Field::new(name, ty, required, description);
        if let Some(example) = schema_example(&f.anns) {
            field.example = example;
        }
        apply_constraints(&mut field, &f.anns);
        let order = if rules.is_empty() {
            None
        } else {
            apply_field_rules(&mut field, &fctx, rules)
        };
        own.push((order, field));
    }
    if own.iter().any(|(o, _)| o.is_some()) {
        own.sort_by(|a, b| match (a.0, b.0) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
    }
    fields.extend(own.into_iter().map(|(_, f)| f));
    path.pop();
    Ty::Object(fields)
}

/// `field.defaultValue` / `field.example` / `field.mock` / `field.schema.*`;
/// returns the `field.order` position.
fn apply_field_rules(field: &mut Field, fctx: &Ctx, rules: &Rules) -> Option<f64> {
    if let Some(v) = rules.str("field.defaultValue", fctx) {
        field.default = Some(v);
    }
    if let Some(v) = rules.str("field.example", fctx) {
        field.example = v;
    }
    if let Some(v) = rules.str("field.mock", fctx) {
        let resolve = rules
            .simple("field.mock.resolveProperty")
            .is_none_or(|r| r.trim() != "false");
        let v = if resolve { rules.substitute_lenient(&v) } else { v };
        field.extra.insert("x-apifox-mock".into(), json!(v));
    }
    if let Some(v) = rules.str("field.schema.title", fctx) {
        field.extra.insert("title".into(), json!(v));
    }
    if let Some(v) = rules.str("field.schema.min.length", fctx).and_then(|v| v.parse::<u64>().ok()) {
        field.min_len = Some(v);
    }
    if let Some(v) = rules.str("field.schema.max.length", fctx).and_then(|v| v.parse::<u64>().ok()) {
        field.max_len = Some(v);
    }
    if let Some(v) = rules.str("field.schema.format", fctx) {
        field.format = Some(v);
    }
    if let Some(v) = rules.str("field.schema.pattern", fctx) {
        field.pattern = Some(v);
    }
    if let Some(v) = rules.str("field.schema.const", fctx) {
        field.extra.insert("const".into(), typed_value(&v, &field.ty));
    }
    if rules.bool("field.schema.read.only", fctx) {
        field.extra.insert("readOnly".into(), json!(true));
    }
    if rules.bool("field.schema.write.only", fctx) {
        field.extra.insert("writeOnly".into(), json!(true));
    }
    rules.str("field.order", fctx).and_then(|v| v.parse::<f64>().ok())
}

/// `"1"` as a number for numeric types, text otherwise.
pub fn typed_value(raw: &str, ty: &Ty) -> Value {
    let base = match ty {
        Ty::Values(base, _) => base.as_ref(),
        other => other,
    };
    match base {
        Ty::Integer | Ty::Long => raw.trim().parse::<i64>().map(Value::from).unwrap_or_else(|_| json!(raw)),
        Ty::Number => raw.trim().parse::<f64>().map(Value::from).unwrap_or_else(|_| json!(raw)),
        Ty::Boolean => json!(raw.trim() == "true"),
        _ => json!(raw),
    }
}

/// `@see UserType` / `{@link UserType}` on a field: the enum's values chosen
/// by `enum.use.custom` / `enum.use.by.type` / `enum.use.ordinal` / `enum.use.name`.
fn see_enum(f: &JavaField, ty: &Ty, cls: &JavaClass, index: &TypeIndex, rules: &Rules) -> Option<Ty> {
    let target = f
        .tags
        .get("see")
        .cloned()
        .or_else(|| f.doc.contains("{@link").then(|| clean_links(&f.doc)))?;
    let target = target.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_alphabetic()))?;
    let target = target.split('#').next()?;
    let simple = target.rsplit('.').next()?;
    let ecls = index.resolve(cls, simple)?;
    if ecls.enum_consts.is_empty() {
        return None;
    }
    let (is_array, elem) = match ty {
        Ty::Array(inner) => (true, inner.as_ref().clone()),
        other => (false, other.clone()),
    };
    let ectx = class_ctx(ecls);
    let by_type = rules.bool("enum.use.by.type", &ectx) || !rules.has("enum.use.by.type");
    let values = if let Some(field) = rules.str("enum.use.custom", &ectx) {
        enum_values_by_field(ecls, &field, index)
    } else if let Some(field) = by_type
        .then(|| {
            ecls.enum_ctor.iter().find(|name| {
                ecls.fields
                    .iter()
                    .find(|ef| &ef.name == *name)
                    .is_some_and(|ef| parse_ty(&ef.ty, index, ecls, false) == elem)
            })
        })
        .flatten()
    {
        enum_values_by_field(ecls, field, index)
    } else if rules.bool("enum.use.ordinal", &ectx) {
        Some(Ty::Values(
            Box::new(Ty::Integer),
            ecls.enum_consts
                .iter()
                .enumerate()
                .map(|(i, c)| (i.to_string(), const_description(c, None)))
                .collect(),
        ))
    } else if rules.bool("enum.use.name", &ectx) {
        Some(Ty::Values(
            Box::new(Ty::String),
            ecls.enum_consts
                .iter()
                .map(|c| (c.name.clone(), const_description(c, None)))
                .collect(),
        ))
    } else {
        None
    }?;
    Some(if is_array { Ty::Array(Box::new(values)) } else { values })
}

/// Values of one enum field across the constants: `ADMIN(1, "管理员")` with
/// field `code` (first constructor argument) -> `1`.
fn enum_values_by_field(ecls: &JavaClass, field: &str, index: &TypeIndex) -> Option<Ty> {
    let pos = ecls.enum_ctor.iter().position(|n| n == field)?;
    let base = ecls
        .fields
        .iter()
        .find(|f| f.name == field)
        .map(|f| parse_ty(&f.ty, index, ecls, false))
        .unwrap_or(Ty::String);
    let items: Vec<(String, String)> = ecls
        .enum_consts
        .iter()
        .filter_map(|c| {
            let raw = c.args.get(pos)?;
            Some((const_literal(raw), const_description(c, Some(pos))))
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    Some(Ty::Values(Box::new(base), items))
}

/// `"x"` -> `x`, `1L` -> `1`.
fn const_literal(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        return unescape_java(&t[1..t.len() - 1]);
    }
    let numeric = t.trim_end_matches(['L', 'l', 'D', 'd', 'F', 'f']);
    if !numeric.is_empty() && numeric.parse::<f64>().is_ok() {
        return numeric.to_string();
    }
    t.to_string()
}

/// The constant's Javadoc, else its first string argument other than the value.
fn const_description(c: &EnumConst, value_pos: Option<usize>) -> String {
    if !c.doc.is_empty() {
        return c.doc.clone();
    }
    c.args
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != value_pos)
        .map(|(_, a)| a.trim())
        .find(|a| a.starts_with('"'))
        .map(const_literal)
        .unwrap_or_else(|| c.name.clone())
}

/// `@JsonProperty("user_name")` / `@JSONField(name = …)` / `@SerializedName` /
/// `@Schema(name = …)` rename the JSON property.
fn field_name(f: &JavaField) -> String {
    for a in &f.anns {
        let key = match a.name.as_str() {
            "JsonProperty" | "SerializedName" | "JSONField" => "value",
            "Schema" | "ApiModelProperty" => "name",
            _ => continue,
        };
        if let Some(v) = ann_string(&a.args, key) {
            if !v.is_empty() {
                return v;
            }
        }
        if matches!(a.name.as_str(), "JsonProperty" | "SerializedName" | "JSONField") {
            if let Some(v) = ann_first_string(a) {
                if !v.is_empty() {
                    return v;
                }
            }
        }
    }
    f.name.clone()
}

/// Bean Validation -> JSON Schema keywords.
fn apply_constraints(field: &mut Field, anns: &[Ann]) {
    // `@Min(1)` has a positional value, `@Min(value = 1)` a named one.
    let arg = |a: &Ann, key: &str| {
        ann_attr(&a.args, key)
            .map(|v| v.trim().trim_matches('"').to_string())
            .or_else(|| {
                let t = a.args.trim();
                if t.is_empty() || t.contains('=') {
                    None
                } else {
                    Some(t.trim_matches('"').to_string())
                }
            })
    };
    let num = |a: &Ann, key: &str| arg(a, key).and_then(|v| v.parse::<f64>().ok());
    let int = |a: &Ann, key: &str| arg(a, key).and_then(|v| v.parse::<u64>().ok());
    for a in anns {
        match a.name.as_str() {
            "Min" => field.min = num(a, "value"),
            "Max" => field.max = num(a, "value"),
            "DecimalMin" => field.min = num(a, "value"),
            "DecimalMax" => field.max = num(a, "value"),
            "Size" => {
                field.min_len = int(a, "min");
                field.max_len = int(a, "max");
            }
            "Length" => {
                field.min_len = int(a, "min");
                field.max_len = int(a, "max");
            }
            "Pattern" => {
                field.pattern = ann_string(&a.args, "regexp")
                    .or_else(|| ann_first_string(a))
                    .map(|p| unescape_java(p.as_str()));
            }
            "Email" => field.format = Some("email".into()),
            _ => {}
        }
    }
}

/// Java string escapes in annotation values: `"^\\d+$"` means `^\d+$`.
fn unescape_java(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}
fn is_hidden(f: &JavaField) -> bool {
    let base = base_type(&f.ty);
    if base.contains("serialVersionUID") || f.name == "serialVersionUID" {
        return true;
    }
    if f.anns.iter().any(|a| a.name == "JsonIgnore") {
        return true;
    }
    // `@JSONField(name = "x")` renames; only `serialize = false` hides.
    if f.anns.iter().any(|a| {
        a.name == "JSONField"
            && (a.args.contains("serialize = false") || a.args.contains("serialize=false"))
    }) {
        return true;
    }
    f.anns.iter().any(|a| {
        matches!(a.name.as_str(), "Schema" | "ApiModelProperty")
            && (a.args.contains("hidden = true") || a.args.contains("hidden=true"))
    })
}

fn schema_description(anns: &[Ann]) -> Option<String> {
    for a in anns {
        if matches!(a.name.as_str(), "Schema" | "ApiModelProperty") {
            if let Some(d) = ann_string(&a.args, "description").or_else(|| ann_string(&a.args, "value")) {
                return Some(d);
            }
        }
    }
    None
}