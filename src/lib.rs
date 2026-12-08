//! OpenIDEA shell for the Apifox export.
//!
//! - **Right tool window `endpoints`** (`web/endpoints.html`): the endpoints
//!   of the open code project, module › controller › folder › endpoint, with
//!   the total count on top. Uploads one endpoint, a folder, a module or
//!   everything; double-click opens the handler.
//!
//! The host stops a call that runs past its CPU budget, so big projects are
//! never scanned in one call: the panel lists controller files with the
//! host's text search and parses them in batches (one timer call each,
//! controllers only, no model types); an upload resolves the types of the
//! files it sends, a chunk of files per call.
//! - **Dialog `bind`** (`web/bind.html`): code module or `module` rule value
//!   -> Apifox project, branch, module and folder, saved in the plugin
//!   storage per project; lists, edits and removes them. Uploading
//!   something unbound opens it.
//! - **Settings › Plugins › Apifox Sync**: server, token and the options
//!   every upload shares (`connection`). Bindings belong to the project and
//!   live in the plugin storage only.
//! - **Gutter buttons** on every handler: locate it in the panel / upload it.
//! - Upload results are written to the Output tab "Apifox Sync" as each
//!   chunk finishes.

use std::collections::{BTreeMap, HashMap, HashSet};

use apifox_core::model::{ApiDoc, Endpoint};
use apifox_core::project::{detect_modules, CodeModule};
use apifox_core::{
    apifox, in_module, java, openapi, postman, prefix_endpoint, rules::RuleBook,
    scan_modules_scoped_rules, select_endpoints, spring, yaml,
};
use openidea_plugin::language_features::{Document, GutterAction, LanguageFeatures};
use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    host, register_plugin, Error, Event, HttpRequest, Invocation, LogLevel, NotificationLevel,
    Plugin, Project, StatusItem, TextQuery,
};
use serde_json::{json, Value};

const TITLE: &str = "Apifox Sync";
const MAX_FILES: u32 = 20_000;
const OPENAPI_PATH: &str = "docs/openapi.json";
const APIFOX_SECRET: &str = "apifox_token";
const DEFAULT_SERVER: &str = "https://api.apifox.com";
const CONNECTION_PAGE: &str = "connection";
const ENDPOINTS_VIEW: &str = "endpoints";
const BIND_DIALOG: &str = "bind";

/// One code module (or `module` rule value) -> one Apifox target.
#[derive(Clone, Debug, PartialEq)]
struct Mapping {
    enabled: bool,
    /// Display name.
    name: String,
    /// Directory relative to the project root; `""` = whole project.
    path: String,
    project_id: String,
    project_name: String,
    branch_id: Option<u64>,
    branch_name: String,
    module_id: Option<u64>,
    module_name: String,
    /// Apifox folder ids; `None` = project root.
    endpoint_folder_id: Option<u64>,
    endpoint_folder_name: String,
    schema_folder_id: Option<u64>,
    /// Overwrite behaviours (`AUTO_MERGE`, `OVERWRITE_EXISTING`, ...).
    endpoint_mode: String,
    schema_mode: String,
    /// Property/parameter naming (`original`, `camel`, `snake`, ...).
    naming: String,
    /// `updateFolderOfChangedEndpoint`.
    update_folder: bool,
    /// `module` rule values (`.apifox-helper.properties`, comma separated)
    /// this binding receives, like the official plugin's module -> project
    /// mapping. Empty: the binding takes its code module's endpoints, minus
    /// those whose `module` has a binding of its own.
    rule_module: String,
}

impl Default for Mapping {
    fn default() -> Self {
        Self {
            enabled: true,
            name: String::new(),
            path: String::new(),
            project_id: String::new(),
            project_name: String::new(),
            branch_id: None,
            branch_name: String::new(),
            module_id: None,
            module_name: String::new(),
            endpoint_folder_id: None,
            endpoint_folder_name: String::new(),
            schema_folder_id: None,
            endpoint_mode: "AUTO_MERGE".into(),
            schema_mode: "AUTO_MERGE".into(),
            naming: "original".into(),
            update_folder: false,
            rule_module: String::new(),
        }
    }
}

impl Mapping {
    fn branch_label(&self) -> String {
        match (&self.branch_name, self.branch_id) {
            (name, _) if !name.is_empty() => name.clone(),
            (_, Some(id)) => format!("分支 #{id}"),
            _ => "(主分支)".to_string(),
        }
    }

    fn module_label(&self) -> String {
        match (&self.module_name, self.module_id) {
            (name, _) if !name.is_empty() => name.clone(),
            (_, Some(id)) => format!("模块 #{id}"),
            _ => "(默认模块)".to_string(),
        }
    }

    fn folder_label(&self) -> String {
        match (&self.endpoint_folder_name, self.endpoint_folder_id) {
            (name, Some(_)) if !name.is_empty() => name.clone(),
            (_, Some(id)) => format!("目录 #{id}"),
            _ => "根目录".to_string(),
        }
    }

    fn display(&self) -> String {
        if !self.rule_module.trim().is_empty() {
            return self.rule_module.trim().to_string();
        }
        match (self.name.as_str(), self.path.as_str()) {
            (name, _) if !name.is_empty() => name.to_string(),
            (_, "") => "（整个项目）".to_string(),
            (_, path) => path.to_string(),
        }
    }

    /// `示例项目 (1000001) · 主分支 · 默认模块 · 根目录`
    fn target(&self) -> String {
        let project = if self.project_name.is_empty() {
            format!("项目 {}", self.project_id)
        } else {
            format!("{} ({})", self.project_name, self.project_id)
        };
        format!("{project} · {} · {} · {}", self.branch_label(), self.module_label(), self.folder_label())
    }

    /// Same code module / `module` value: one binding replaces the other.
    fn same_key(&self, other: &Mapping) -> bool {
        self.path == other.path && self.rule_module.trim() == other.rule_module.trim()
    }

    /// The JSON the plugin storage keeps (read back by [`mapping_from`]).
    fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "name": self.name,
            "path": self.path,
            "projectId": self.project_id,
            "projectName": self.project_name,
            "branchId": self.branch_id,
            "branchName": self.branch_name,
            "moduleId": self.module_id,
            "moduleName": self.module_name,
            "endpointFolderId": self.endpoint_folder_id,
            "endpointFolderName": self.endpoint_folder_name,
            "schemaFolderId": self.schema_folder_id,
            "endpointMode": self.endpoint_mode,
            "schemaMode": self.schema_mode,
            "naming": self.naming,
            "updateFolder": self.update_folder,
            "ruleModule": self.rule_module,
        })
    }
}

/// A group of the panel: a code module or a `module` rule value.
#[derive(Clone, Debug, PartialEq)]
struct Group {
    /// `code:<path>` or `rule:<value>`.
    key: String,
    name: String,
}

/// Timer ids: the next scan batch / the next upload chunk.
const TIMER_SCAN: &str = "apifox-scan";
const TIMER_UPLOAD: &str = "apifox-upload";
/// Status bar item showing the running upload.
const UPLOAD_STATUS: &str = "apifox-upload";
const TICK_MS: u32 = 250;
/// One scan call parses at most this much controller source…
const SCAN_BATCH_BYTES: usize = 4_000_000;
const SCAN_BATCH_FILES: usize = 400;
/// …and reads at most this many files (without the text search every Java
/// file is read to find the controllers).
const SCAN_BATCH_READS: usize = 1_500;
/// Controller files one upload call resolves and sends.
const UPLOAD_CHUNK_FILES: usize = 80;

/// The endpoints of the controller files scanned so far: method, path, name
/// and the rules (`module`, `folder.name`, `ignore`…); model types are not
/// resolved here.
struct Scan {
    root: String,
    endpoints: Vec<Endpoint>,
    /// Per endpoint: index into `groups`.
    group_of: Vec<usize>,
    groups: Vec<Group>,
    modules: Vec<CodeModule>,
    book: RuleBook,
    /// `(directory, context-path)` of the Spring config files.
    contexts: Vec<(String, String)>,
    /// Files to scan, in order; the first `next` are done.
    files: Vec<String>,
    next: usize,
    /// Rule config files read and script rules skipped.
    rules: (usize, usize),
    /// `http.timeOut` of the root config, in milliseconds.
    timeout_ms: Option<u32>,
}

impl Scan {
    fn done(&self) -> bool {
        self.next >= self.files.len()
    }

    /// Adds the endpoints of freshly parsed files (context-path applied).
    fn add(&mut self, found: Vec<Endpoint>) -> usize {
        let root_name = self.root.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or("项目").to_string();
        let first = self.endpoints.len();
        for mut ep in found {
            if let Some(prefix) = context_for(&ep.source, &self.contexts) {
                prefix_endpoint(&mut ep, &prefix);
            }
            let group = if !ep.module.trim().is_empty() {
                Group { key: format!("rule:{}", ep.module.trim()), name: ep.module.trim().to_string() }
            } else {
                match module_of(&self.modules, &ep.source) {
                    Some(m) => Group { key: format!("code:{}", m.path), name: m.name.clone() },
                    None => Group { key: "code:".into(), name: root_name.clone() },
                }
            };
            let gi = match self.groups.iter().position(|g| g.key == group.key) {
                Some(gi) => gi,
                None => {
                    self.groups.push(group);
                    self.groups.len() - 1
                }
            };
            self.group_of.push(gi);
            self.endpoints.push(ep);
        }
        first
    }

    /// Drops the endpoints of `sources` (about to be parsed again).
    fn forget(&mut self, sources: &HashSet<String>) {
        if !self.endpoints.iter().any(|ep| sources.contains(&ep.source)) {
            return;
        }
        let mut i = 0;
        while i < self.endpoints.len() {
            if sources.contains(&self.endpoints[i].source) {
                self.endpoints.remove(i);
                self.group_of.remove(i);
            } else {
                i += 1;
            }
        }
    }
}

/// One upload call: some controller files of one binding.
struct UploadJob {
    binding: Mapping,
    files: Vec<String>,
    /// [`endpoint_key`]s to send from those files.
    keys: HashSet<String>,
}

/// An upload in progress, a [`UploadJob`] per timer call.
struct Upload {
    root: String,
    jobs: Vec<UploadJob>,
    next: usize,
    /// Every Java source of the project: where model types are looked up.
    java: Vec<String>,
    book: RuleBook,
    contexts: Vec<(String, String)>,
    timeout_ms: Option<u32>,
    total: usize,
    /// Endpoints of the batches sent so far.
    sent: usize,
    created: u64,
    updated: u64,
    failed: u64,
    problems: Vec<String>,
    unbound: Vec<String>,
}

/// Lazily loaded Apifox teams/projects/branches/modules/folders for the
/// binding dialog.
#[derive(Default)]
struct IdCache {
    teams: Option<Result<Vec<apifox::Named>, String>>,
    projects: HashMap<u64, Result<Vec<apifox::Named>, String>>,
    branches: HashMap<u64, Result<Vec<apifox::Branch>, String>>,
    /// (project, branch) -> modules
    modules: HashMap<(u64, u64), Result<Vec<apifox::Module>, String>>,
    /// (project, branch, module) -> (endpoint folders, schema folders)
    folders: HashMap<(u64, u64, u64), (Vec<apifox::Folder>, Vec<apifox::Folder>)>,
}

#[derive(Default)]
pub struct Main {
    scan: Option<Scan>,
    /// Bumped by every new scan.
    version: u64,
    /// `(source, line)` the panel should select (located from the gutter).
    focus: Option<(String, u32)>,
    status: Option<String>,
    /// Upload waiting for the scan to finish: the selected paths (empty = all).
    pending_sync: Option<Vec<String>>,
    upload: Option<Upload>,
    /// Group the binding dialog opens on.
    bind_group: Option<String>,
    ids: IdCache,
}

impl Plugin for Main {
    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "sync-apifox" => self.sync(ctx),
            "reveal-endpoint" => self.reveal_endpoint(ctx, arg.unwrap_or_default()),
            "show-endpoints" => {
                host::reveal_view(ENDPOINTS_VIEW)?;
                Ok(None)
            }
            "refresh-endpoints" => {
                let project = ctx.project().ok_or("请先打开一个 Java 项目")?;
                self.start_scan(&project)?;
                Ok(None)
            }
            "open-binding" => {
                self.open_bind(arg.filter(|a| !a.is_empty()).map(str::to_string))?;
                Ok(None)
            }
            "open-settings" => {
                host::open_settings(Some(CONNECTION_PAGE))?;
                Ok(None)
            }
            "test-connection" => test_connection(ctx),
            "export-openapi" => export(ctx),
            "export-yaml" => export_yaml(ctx),
            "export-postman" => export_postman(ctx),
            "configure-apifox" => configure(ctx),
            other => Err(format!("未知命令 {other}").into()),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        for event in events {
            let Event::Timer(id) = event else { continue };
            let result = match id.as_str() {
                TIMER_SCAN => self.scan_tick(ctx),
                TIMER_UPLOAD => self.upload_tick(ctx),
                _ => Ok(()),
            };
            if let Err(e) = result {
                let text = e.to_string();
                host::log(LogLevel::Warn, &format!("{TITLE} {text}"));
                if id == TIMER_UPLOAD {
                    // Ends the upload with its one balloon.
                    self.finish_upload(Some(text));
                } else {
                    self.post_status(&text);
                }
            }
        }
    }
}

impl LanguageFeatures for Main {
    /// A bookmark-like button on every handler line that locates it in the
    /// endpoint panel. The argument is `<path>|<1-based line>`.
    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        if !doc.path.to_ascii_lowercase().ends_with(".java") || !is_endpoint_text(&doc.text) {
            return Vec::new();
        }
        let file = java::parse_file(&doc.text);
        let mut out = Vec::new();
        for line in spring::handler_lines(&file) {
            let arg = format!("{}|{line}", doc.path);
            out.push(GutterAction {
                line: line.saturating_sub(1),
                icon: Some("icons/locate.svg".into()),
                tooltip: "在「接口预览」中定位".into(),
                command: "reveal-endpoint".into(),
                argument: Some(arg),
            });
        }
        out
    }
}

impl Views for Main {
    fn render(
        &mut self,
        view: &str,
        _viewport: Option<Viewport>,
        ctx: &Invocation,
    ) -> Result<View, Error> {
        // `endpoints` and `bind` are web pages of the package.
        let _ = (view, ctx);
        Ok(View::message(""))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        match view {
            BIND_DIALOG => self.handle_bind(event, ctx),
            _ => self.handle_endpoints(event, ctx),
        }
    }
}

/// A message of a web page: `{"t": "...", ...}`.
fn page_message(event: &ViewEvent) -> Option<(String, Value)> {
    let ViewEvent::Message(text) = event else { return None };
    let msg: Value = serde_json::from_str(text).ok()?;
    let t = msg.get("t")?.as_str()?.to_string();
    Some((t, msg))
}

fn post(view: &str, msg: Value) {
    let _ = host::post_view_message(view, &msg.to_string());
}

/// Identifies an endpoint across scans: `source#line#METHOD#path`.
fn endpoint_key(ep: &Endpoint) -> String {
    format!("{}#{}#{}#{}", ep.source, ep.line, ep.method, ep.path)
}

fn join_root(root: &str, rel: &str) -> String {
    format!("{}/{}", root.trim_end_matches(['/', '\\']), rel)
}

/// The window's project, or (in a timer call) the open project at `root`.
fn project_at(ctx: &Invocation, root: &str) -> Option<Project> {
    if let Some(p) = ctx.project() {
        if p.root().unwrap_or_default() == root {
            return Some(p);
        }
    }
    host::projects().ok()?.into_iter().find(|p| p.root().unwrap_or_default() == root)
}

/* ---------- endpoint panel ---------- */

impl Main {
    /// Starts (or restarts) the scan of `project`: lists the controller
    /// files, then parses them a batch per call.
    fn start_scan(&mut self, project: &Project) -> Result<(), Error> {
        let root = project.root().unwrap_or_default();
        self.version += 1;
        let files = controller_files(project, &root);
        let book = rule_book(project, &root, &[]);
        let timeout_ms = book
            .for_path("")
            .simple("http.timeOut")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .filter(|v| *v > 0)
            .map(|secs| secs.saturating_mul(1000));
        self.scan = Some(Scan {
            root: root.clone(),
            endpoints: Vec::new(),
            group_of: Vec::new(),
            groups: Vec::new(),
            modules: code_modules(project, &root),
            rules: book.summary(),
            book,
            contexts: context_paths(project, &root),
            files,
            next: 0,
            timeout_ms,
        });
        self.status = None;
        self.push_data();
        host::schedule(TIMER_SCAN, TICK_MS)?;
        Ok(())
    }

    /// Makes sure `project` has a scan (finished or running).
    fn ensure_scan(&mut self, project: &Project) -> Result<(), Error> {
        let root = project.root().unwrap_or_default();
        if self.scan.as_ref().is_some_and(|s| s.root == root) {
            if self.scan.as_ref().is_some_and(|s| !s.done()) {
                host::schedule(TIMER_SCAN, TICK_MS)?;
            }
            return Ok(());
        }
        self.start_scan(project)
    }

    fn scan_tick(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let Some(root) = self.scan.as_ref().filter(|s| !s.done()).map(|s| s.root.clone()) else {
            return Ok(());
        };
        let project = project_at(ctx, &root).ok_or("项目已关闭")?;
        let scan = self.scan.as_mut().expect("checked above");
        let mut batch: Vec<String> = Vec::new();
        let mut texts: HashMap<String, String> = HashMap::new();
        let (mut bytes, mut reads) = (0usize, 0usize);
        while !scan.done() && bytes < SCAN_BATCH_BYTES && batch.len() < SCAN_BATCH_FILES && reads < SCAN_BATCH_READS {
            let rel = scan.files[scan.next].clone();
            scan.next += 1;
            reads += 1;
            let Ok(text) = project.read_file(&join_root(&root, &rel)) else { continue };
            if is_endpoint_text(&text) {
                bytes += text.len();
                texts.insert(rel.clone(), text);
                batch.push(rel);
            }
        }
        let first = if batch.is_empty() {
            scan.endpoints.len()
        } else {
            scan.forget(&batch.iter().cloned().collect());
            let found = light_scan(&batch, &texts, &scan.book);
            scan.add(found)
        };
        let done = scan.done();
        self.post_append(first);
        if !done {
            host::schedule(TIMER_SCAN, TICK_MS)?;
            return Ok(());
        }
        if let Some((source, line)) = self.focus.clone() {
            post(ENDPOINTS_VIEW, json!({ "t": "focus", "source": source, "line": line }));
        }
        if let Some(selected) = self.pending_sync.take() {
            self.sync_selected(&project, &selected)?;
        }
        Ok(())
    }

    fn scan_status(&self) -> String {
        if let Some(status) = &self.status {
            return status.clone();
        }
        match &self.scan {
            None => "尚未扫描".to_string(),
            Some(s) if !s.done() => format!(
                "正在扫描 {}/{} 个文件，已找到 {} 个接口…",
                s.next,
                s.files.len(),
                s.endpoints.len()
            ),
            Some(s) => format!(
                "{} 个 Controller 文件，{} 个接口{}；双击接口跳到代码，右键可上传或绑定",
                s.files.len(),
                s.endpoints.len(),
                rule_summary_text(s.rules)
            ),
        }
    }

    /// `[method, name, path, group, source, folder, line]` per endpoint.
    fn rows(&self, from: usize) -> Vec<Value> {
        let Some(scan) = &self.scan else { return Vec::new() };
        scan.endpoints
            .iter()
            .enumerate()
            .skip(from)
            .map(|(i, ep)| json!([ep.method, endpoint_name(ep), ep.path, scan.group_of[i], ep.source, folder_path(ep), ep.line]))
            .collect()
    }

    fn groups_json(&self) -> Vec<Value> {
        self.scan
            .as_ref()
            .map(|s| s.groups.iter().map(|g| json!({ "key": g.key, "name": g.name })).collect())
            .unwrap_or_default()
    }

    fn progress(&self) -> Value {
        match &self.scan {
            Some(s) => json!({ "done": s.next, "total": s.files.len(), "complete": s.done() }),
            None => json!({ "done": 0, "total": 0, "complete": false }),
        }
    }

    /// The panel's whole content.
    fn push_data(&self) {
        post(
            ENDPOINTS_VIEW,
            json!({
                "t": "data", "v": self.version, "groups": self.groups_json(), "eps": self.rows(0),
                "progress": self.progress(), "status": self.scan_status(),
            }),
        );
    }

    /// The endpoints from index `first` on, after a batch.
    fn post_append(&self, first: usize) {
        post(
            ENDPOINTS_VIEW,
            json!({
                "t": "append", "v": self.version, "groups": self.groups_json(), "eps": self.rows(first),
                "progress": self.progress(), "status": self.scan_status(),
            }),
        );
    }

    fn post_status(&mut self, text: &str) {
        self.status = Some(text.to_string());
        post(ENDPOINTS_VIEW, json!({ "t": "status", "text": text }));
    }

    fn handle_endpoints(&mut self, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        let Some((t, msg)) = page_message(&event) else { return Ok(()) };
        let Some(project) = ctx.project() else {
            post(ENDPOINTS_VIEW, json!({ "t": "data", "v": 0, "groups": [], "eps": [], "status": "请先打开一个 Java 项目" }));
            return Ok(());
        };
        let result: Result<(), Error> = (|| {
            match t.as_str() {
                "ready" => {
                    let root = project.root().unwrap_or_default();
                    if self.scan.as_ref().is_some_and(|s| s.root == root) {
                        self.push_data();
                        self.ensure_scan(&project)?;
                        if let Some((source, line)) = self.focus.clone() {
                            post(ENDPOINTS_VIEW, json!({ "t": "focus", "source": source, "line": line }));
                        }
                    } else {
                        self.start_scan(&project)?;
                    }
                }
                "refresh" => self.start_scan(&project)?,
                "open" => {
                    let key = msg.get("key").and_then(Value::as_str).unwrap_or_default();
                    self.open_source(key)?;
                }
                "upload" => {
                    let keys: Vec<String> = msg
                        .get("keys")
                        .and_then(Value::as_array)
                        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    self.upload_keys(ctx, &project, &keys)?;
                }
                "uploadAll" => {
                    self.sync(ctx)?;
                }
                "bind" => {
                    self.open_bind(msg.get("key").and_then(Value::as_str).map(str::to_string))?;
                }
                "settings" => host::open_settings(Some(CONNECTION_PAGE))?,
                "copy" => {
                    // The page's own `navigator.clipboard` was refused.
                    let text = msg.get("text").and_then(Value::as_str).unwrap_or_default();
                    let what = msg.get("what").and_then(Value::as_str).unwrap_or_default();
                    match host::copy_to_clipboard(text) {
                        Ok(()) => self.post_status(&format!("已复制{what}：{text}")),
                        Err(_) => {
                            self.post_status("复制需要「剪贴板」权限：请在打开的权限页中允许");
                            let _ = host::open_permissions();
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        })();
        if let Err(e) = result {
            if !matches!(e, Error::Cancelled) {
                let text = e.to_string();
                self.post_status(&text);
                host::notify(NotificationLevel::Warning, TITLE, &text);
            }
        }
        Ok(())
    }

    fn index_of_key(&self, key: &str) -> Option<usize> {
        self.scan.as_ref()?.endpoints.iter().position(|ep| endpoint_key(ep) == key)
    }

    fn open_source(&self, key: &str) -> Result<(), Error> {
        let scan = self.scan.as_ref().ok_or("接口尚未扫描")?;
        let ep = self.index_of_key(key).map(|i| &scan.endpoints[i]).ok_or("接口已变化，请刷新")?;
        host::open_location(&join_root(&scan.root, &ep.source), ep.line.saturating_sub(1), 0)
    }

    /// Parses `rel` again (the editor may have changed it) and sends the
    /// panel its endpoints.
    fn refresh_file(&mut self, project: &Project, rel: &str) {
        let Some(scan) = self.scan.as_mut() else { return };
        let mut texts = HashMap::new();
        if let Ok(text) = project.read_file(&join_root(&scan.root, rel)) {
            texts.insert(rel.to_string(), text);
        }
        let mut gone = HashSet::new();
        gone.insert(rel.to_string());
        scan.forget(&gone);
        let found = if texts.is_empty() { Vec::new() } else { light_scan(&[rel.to_string()], &texts, &scan.book) };
        let first = scan.add(found);
        let rows = self.rows(first);
        post(
            ENDPOINTS_VIEW,
            json!({ "t": "file", "v": self.version, "source": rel, "groups": self.groups_json(), "eps": rows }),
        );
    }

    /// The scanned endpoint of the handler at `<path>|<line>`, parsed afresh.
    fn handler_at(&mut self, ctx: &Invocation, arg: &str) -> Result<(Project, String, u32), Error> {
        let project = ctx.project().ok_or("请先打开一个 Java 项目")?;
        let root = project.root().unwrap_or_default();
        let (path, line) = arg.rsplit_once('|').ok_or("参数错误")?;
        let line = line.trim().parse::<u32>().map_err(|_| "参数错误")?;
        let rel = relative_to_root(&root, path);
        self.ensure_scan(&project)?;
        self.refresh_file(&project, &rel);
        Ok((project, rel, line))
    }

    fn reveal_endpoint(&mut self, ctx: &Invocation, arg: &str) -> Result<Option<String>, Error> {
        let (_, rel, line) = self.handler_at(ctx, arg)?;
        host::reveal_view(ENDPOINTS_VIEW)?;
        let found = self
            .scan
            .as_ref()
            .is_some_and(|s| s.endpoints.iter().any(|ep| ep.source == rel && ep.line == line));
        if !found {
            let text = "这个方法不在接口列表里（被 ignore 规则忽略，或不是接口方法）";
            self.post_status(text);
            return Ok(Some(text.to_string()));
        }
        self.focus = Some((rel.clone(), line));
        post(ENDPOINTS_VIEW, json!({ "t": "focus", "source": rel, "line": line }));
        Ok(None)
    }

    /// Uploads everything, or (from the project view) the endpoints declared
    /// in the selected files and folders; waits for a running scan.
    fn sync(&mut self, ctx: &Invocation) -> Result<Option<String>, Error> {
        let project = ctx.project().ok_or("请先打开一个 Java 项目再运行该命令")?;
        let root = project.root().unwrap_or_default();
        let selected: Vec<String> = ctx
            .selected_paths()
            .iter()
            .map(|p| relative_to_root(&root, p))
            .filter(|p| !p.is_empty())
            .collect();
        if load_bindings(&project, &root).is_empty() {
            // Nothing bound at all: bind first, no need to wait for the scan.
            let modules = match self.scan.as_ref().filter(|s| s.root == root) {
                Some(s) => s.modules.clone(),
                None => code_modules(&project, &root),
            };
            let at = selected.first().map(String::as_str).unwrap_or("");
            let group = module_of(&modules, at).filter(|_| !at.is_empty()).map(|m| format!("code:{}", m.path));
            return self.ask_binding(group);
        }
        if !ensure_token()? {
            return Ok(None);
        }
        self.ensure_scan(&project)?;
        if self.scan.as_ref().is_some_and(|s| !s.done()) {
            self.pending_sync = Some(selected);
            let text = "正在扫描接口，扫描完成后自动上传";
            self.post_status(text);
            return Ok(Some(text.to_string()));
        }
        self.sync_selected(&project, &selected)
    }

    fn sync_selected(&mut self, project: &Project, selected: &[String]) -> Result<Option<String>, Error> {
        let scan = self.scan.as_ref().ok_or("扫描失败")?;
        let picks: Vec<usize> = scan
            .endpoints
            .iter()
            .enumerate()
            .filter(|(_, ep)| selected.is_empty() || selected.iter().any(|s| in_module(&ep.source, s.trim_end_matches('/'))))
            .map(|(i, _)| i)
            .collect();
        if picks.is_empty() {
            return Err(if selected.is_empty() { "项目里没有找到接口" } else { "选中的文件里没有接口" }.into());
        }
        self.start_upload(project, &picks)
    }

    fn upload_keys(&mut self, ctx: &Invocation, project: &Project, keys: &[String]) -> Result<Option<String>, Error> {
        let wanted: HashSet<&str> = keys.iter().map(String::as_str).collect();
        let picks: Vec<usize> = self
            .scan
            .as_ref()
            .map(|s| {
                s.endpoints
                    .iter()
                    .enumerate()
                    .filter(|(_, ep)| wanted.contains(endpoint_key(ep).as_str()))
                    .map(|(i, _)| i)
                    .collect()
            })
            .unwrap_or_default();
        if picks.is_empty() {
            return Err("选中的接口已变化，请刷新接口列表".into());
        }
        let _ = ctx;
        if !ensure_token()? {
            return Ok(None);
        }
        self.start_upload(project, &picks)
    }

    /// Nothing is bound for `group`: say so and open the binding dialog.
    fn ask_binding(&mut self, group: Option<String>) -> Result<Option<String>, Error> {
        let name = group
            .as_deref()
            .and_then(|key| self.group_name(key))
            .unwrap_or_else(|| "代码".to_string());
        let message = format!("{name} 还没有绑定 Apifox 项目，请选择要导入的 Apifox 项目");
        self.post_status(&message);
        self.show_bind(group, &message);
        Ok(Some(message))
    }

    fn group_name(&self, key: &str) -> Option<String> {
        self.scan.as_ref()?.groups.iter().find(|g| g.key == key).map(|g| g.name.clone())
    }

    /// `(binding, its endpoints)` for `picks`, and the groups nothing binds.
    fn plan(&self, bindings: &[Mapping], picks: &[usize]) -> (BTreeMap<usize, Vec<usize>>, Vec<String>) {
        let mut jobs: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        let mut unbound: Vec<String> = Vec::new();
        let Some(scan) = &self.scan else { return (jobs, unbound) };
        for &i in picks {
            let Some(ep) = scan.endpoints.get(i) else { continue };
            match binding_for(bindings, &ep.module, &ep.source) {
                Some(b) => jobs.entry(b).or_default().push(i),
                None => {
                    let key = scan.groups[scan.group_of[i]].key.clone();
                    if !unbound.contains(&key) {
                        unbound.push(key);
                    }
                }
            }
        }
        (jobs, unbound)
    }

    /// Queues the upload of `picks`: per binding, chunks of files.
    fn start_upload(&mut self, project: &Project, picks: &[usize]) -> Result<Option<String>, Error> {
        if self.upload.is_some() {
            return Err("上一次上传还没完成，请稍候（进度见「接口预览」底部）".into());
        }
        let scan = self.scan.as_ref().ok_or("接口尚未扫描")?;
        let root = scan.root.clone();
        let bindings = load_bindings(project, &root);
        let (plan, unbound) = self.plan(&bindings, picks);
        if plan.is_empty() {
            return self.ask_binding(unbound.first().cloned());
        }
        let mut jobs: Vec<UploadJob> = Vec::new();
        let mut total = 0usize;
        for (b, idx) in plan {
            let mut files: Vec<String> = Vec::new();
            let mut keys: HashMap<String, HashSet<String>> = HashMap::new();
            for i in idx {
                let ep = &scan.endpoints[i];
                if !files.contains(&ep.source) {
                    files.push(ep.source.clone());
                }
                keys.entry(ep.source.clone()).or_default().insert(endpoint_key(ep));
                total += 1;
            }
            let mut binding = bindings[b].clone();
            apply_common_options(&mut binding);
            for chunk in files.chunks(UPLOAD_CHUNK_FILES) {
                jobs.push(UploadJob {
                    binding: binding.clone(),
                    files: chunk.to_vec(),
                    keys: chunk.iter().flat_map(|f| keys.get(f).cloned().unwrap_or_default()).collect(),
                });
            }
        }
        let java: Vec<String> = project
            .find_files("**/*.java", MAX_FILES)?
            .iter()
            .map(|p| relative_to_root(&root, p))
            .filter(|rel| is_doc_source(rel))
            .collect();
        let unbound_names: Vec<String> = unbound.iter().filter_map(|k| self.group_name(k)).collect();
        let bound_names: Vec<String> = {
            let mut names: Vec<String> = jobs.iter().map(|j| j.binding.display()).collect();
            names.dedup();
            names
        };
        let message = format!("正在上传 {total} 个接口 → {}", bound_names.join("、"));
        host::log(
            LogLevel::Info,
            &format!("{TITLE} {message}（分 {} 批）{}", jobs.len(), rule_summary_text(scan.rules)),
        );
        self.upload = Some(Upload {
            root,
            jobs,
            next: 0,
            java,
            book: scan.book.clone(),
            contexts: scan.contexts.clone(),
            timeout_ms: scan.timeout_ms,
            total,
            sent: 0,
            created: 0,
            updated: 0,
            failed: 0,
            problems: Vec::new(),
            unbound: unbound_names,
        });
        self.post_status(&message);
        self.show_upload_progress();
        if let Err(e) = host::schedule(TIMER_UPLOAD, TICK_MS) {
            self.finish_upload(Some(e.to_string()));
            return Ok(None);
        }
        if !unbound.is_empty() {
            let names: Vec<String> = unbound.iter().filter_map(|k| self.group_name(k)).collect();
            let text = format!("{} 还没有绑定 Apifox 项目，这些接口没有上传", names.join("、"));
            self.show_bind(unbound.first().cloned(), &text);
        }
        Ok(None)
    }

    /// Sends the next chunk of the running upload.
    fn upload_tick(&mut self, ctx: &Invocation) -> Result<(), Error> {
        let Some(up) = self.upload.as_mut() else { return Ok(()) };
        let Some(project) = project_at(ctx, &up.root) else {
            return Err("项目已关闭，上传中止".into());
        };
        let n = up.next;
        let count = up.jobs.len();
        let job = &up.jobs[n];
        let row = &job.binding;
        // A plain call has 5 s, which Apifox's import often needs on its own (the
        // request was cut off: "operation timed out"). An open task gives the call
        // the 60 s background budget, renewed by every report.
        let task = host::begin_task(&format!("Apifox 上传 第 {}/{count} 批", n + 1), false);
        let mut text = format!(" [{}] 第 {}/{count} 批 → {}\n", row.display(), n + 1, row.target());
        // Only files that still declare endpoints: a selection without any
        // makes the core scan the whole module.
        let root = up.root.clone();
        let mut texts: HashMap<String, String> = HashMap::new();
        for f in &job.files {
            if let Ok(t) = project.read_file(&join_root(&root, f)) {
                if is_endpoint_text(&t) {
                    texts.insert(f.clone(), t);
                }
            }
        }
        let files: Vec<String> = job.files.iter().filter(|f| texts.contains_key(*f)).cloned().collect();
        let doc = if files.is_empty() {
            None
        } else {
            let scanned = scan_modules_scoped_rules(
                &up.java,
                |rel| match texts.get(rel) {
                    Some(t) => Some(t.clone()),
                    None => project.read_file(&join_root(&root, rel)).ok(),
                },
                &[String::new()],
                &files,
                &up.book,
            );
            scanned.docs.into_iter().next().map(|mut doc| {
                for ep in &mut doc.endpoints {
                    if let Some(prefix) = context_for(&ep.source, &up.contexts) {
                        prefix_endpoint(ep, &prefix);
                    }
                }
                let keep: Vec<usize> = doc
                    .endpoints
                    .iter()
                    .enumerate()
                    .filter(|(_, ep)| job.keys.contains(&endpoint_key(ep)))
                    .map(|(i, _)| i)
                    .collect();
                let mut doc = select_endpoints(&doc, &keep);
                apifox_core::naming::apply(&mut doc, apifox_core::naming::Naming::parse(&row.naming));
                doc
            })
        };
        match doc.filter(|d| !d.endpoints.is_empty()) {
            None => text.push_str("  代码已变化，这一批没有找到要上传的接口（刷新接口列表后再试）\n"),
            Some(doc) => {
                let json = openapi::render(&doc);
                let opts = apifox::ImportOptions {
                    branch_id: row.branch_id,
                    module_id: row.module_id,
                    endpoint_folder_id: row.endpoint_folder_id,
                    schema_folder_id: row.schema_folder_id,
                    endpoint_mode: row.endpoint_mode.clone(),
                    schema_mode: row.schema_mode.clone(),
                    update_folder: row.update_folder,
                };
                let request = apifox::import_request(&row.project_id, &json, &opts);
                let url = rewrite_server(&request.url, &server_base(&root));
                let mut req = HttpRequest::post(&url, request.body.clone());
                for (name, value) in &request.headers {
                    req = req.header(name.as_str(), value.as_str());
                }
                req.timeout_ms = Some(up.timeout_ms.unwrap_or(60_000));
                task.report(n as u32, Some(count as u32), Some("等待 Apifox 导入…"));
                let (outcome, raw) = match host::fetch(&req) {
                    Ok(response) => {
                        let raw = response.text();
                        (apifox::parse_response(response.status, &raw), raw)
                    }
                    Err(e) => (Err(e.to_string()), String::new()),
                };
                match outcome {
                    Ok(result) => {
                        let nothing = result.created + result.updated + result.ignored + result.failed
                            + result.schemas_created + result.schemas_updated
                            == 0;
                        if nothing && result.errors.is_empty() {
                            let raw: String = raw.chars().take(1500).collect();
                            text.push_str(&format!(
                                "  ⚠ Apifox 没有新建、更新或忽略任何接口。请求选项：分支 {}，模块 {}，目录 {}，覆盖策略 {}；Apifox 原始响应：{raw}\n",
                                row.branch_id.map(|v| v.to_string()).unwrap_or_else(|| "主分支".into()),
                                row.module_id.map(|v| v.to_string()).unwrap_or_else(|| "默认".into()),
                                row.endpoint_folder_id.map(|v| v.to_string()).unwrap_or_else(|| "根目录".into()),
                                row.endpoint_mode,
                            ));
                            up.problems.push(format!("{}：Apifox 没有导入任何接口", row.display()));
                        }
                        up.created += result.created;
                        up.updated += result.updated;
                        up.failed += result.failed;
                        text.push_str(&format!("  ✔ {}\n", result.summary()));
                        for e in &result.errors {
                            text.push_str(&format!("  ✘ {e}\n"));
                        }
                        if !result.errors.is_empty() {
                            up.problems.push(format!("{}：{}", row.display(), result.errors.join("；")));
                        }
                        host::log(LogLevel::Info, &format!("{TITLE} {} → {}: {}", row.display(), row.target(), result.summary()));
                    }
                    Err(e) => {
                        up.failed += 1;
                        text.push_str(&format!("  ✘ 导入失败：{e}\n"));
                        up.problems.push(format!("{}：{e}", row.display()));
                        host::log(LogLevel::Warn, &format!("{TITLE} {} → {}: {e}", row.display(), row.target()));
                    }
                }
            }
        }
        host::log(LogLevel::Info, &format!("{TITLE}{text}"));
        up.sent += up.jobs[n].keys.len();
        up.next += 1;
        if up.next < count {
            self.show_upload_progress();
            host::schedule(TIMER_UPLOAD, TICK_MS)?;
            return Ok(());
        }
        self.finish_upload(None);
        Ok(())
    }

    /// Progress of the running upload: a status bar item and the panel's status line.
    fn show_upload_progress(&mut self) {
        let Some(up) = &self.upload else { return };
        let count = up.jobs.len().max(1);
        const CELLS: usize = 10;
        let filled = up.next * CELLS / count;
        let bar: String = "▰".repeat(filled) + &"▱".repeat(CELLS - filled);
        let mut counts = format!("新建 {}，更新 {}", up.created, up.updated);
        if up.failed > 0 || !up.problems.is_empty() {
            counts.push_str(&format!("，失败 {}", up.failed.max(up.problems.len() as u64)));
        }
        let text = format!("Apifox 上传 {bar} {}/{count} 批", up.next);
        let tooltip = format!("已发送 {}/{} 个接口：{counts}。点击打开「接口预览」", up.sent, up.total);
        host::set_status_item(
            UPLOAD_STATUS,
            &StatusItem { text, tooltip: Some(tooltip), command: Some("show-endpoints".into()) },
        );
        let status = format!("正在上传 {}/{} 个接口（第 {}/{count} 批）：{counts}", up.sent, up.total, up.next);
        self.post_status(&status);
    }

    /// Ends the upload (`abort`: why it stopped early): removes the progress
    /// and shows its one balloon, an error one listing the problems if any.
    fn finish_upload(&mut self, abort: Option<String>) {
        host::remove_status_item(UPLOAD_STATUS);
        let Some(up) = self.upload.take() else {
            if let Some(e) = abort {
                self.post_status(&e);
                host::notify(NotificationLevel::Error, TITLE, &e);
            }
            return;
        };
        let mut message = match &abort {
            None => format!("上传完成：{} 个接口，新建 {}，更新 {}", up.total, up.created, up.updated),
            Some(_) => format!(
                "上传中断：已发送 {}/{} 个接口，新建 {}，更新 {}",
                up.sent, up.total, up.created, up.updated
            ),
        };
        if up.failed > 0 {
            message.push_str(&format!("，失败 {}", up.failed));
        }
        if !up.unbound.is_empty() {
            message.push_str(&format!("；未绑定、未上传：{}", up.unbound.join("、")));
        }
        host::log(LogLevel::Info, &format!("{TITLE} 合计：{message}"));
        self.post_status(&message);
        let mut problems: Vec<String> = abort.into_iter().collect();
        problems.extend(up.problems);
        // Errors stay until closed (IDE rule), so they are not missed; the rest fade out.
        let level = if problems.is_empty() && up.failed == 0 {
            NotificationLevel::Info
        } else {
            NotificationLevel::Error
        };
        let mut body = message;
        const SHOWN: usize = 8;
        for p in problems.iter().take(SHOWN) {
            let p: String = p.chars().take(300).collect();
            body.push_str(&format!("\n✘ {p}"));
        }
        if problems.len() > SHOWN {
            body.push_str(&format!("\n… 另有 {} 条（见 IDE 日志）", problems.len() - SHOWN));
        }
        host::notify(level, TITLE, &body);
    }
}

/// Display name of an endpoint: its summary, else the handler name.
fn endpoint_name(ep: &Endpoint) -> String {
    [ep.summary.trim(), ep.operation_id.trim(), ep.path.trim()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_string()
}

/// The `folder.name` rule as clean segments: `大屏/事件`.
fn folder_path(ep: &Endpoint) -> String {
    ep.folder
        .as_deref()
        .unwrap_or("")
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("/")
}

/// The deepest detected module holding `source`.
fn module_of<'a>(modules: &'a [CodeModule], source: &str) -> Option<&'a CodeModule> {
    modules
        .iter()
        .filter(|m| in_module(source, &m.path))
        .max_by_key(|m| m.path.len())
}

/// The binding an endpoint uploads to: its `module` rule value's, else its
/// code module's (the deepest bound directory).
fn binding_for(bindings: &[Mapping], module: &str, source: &str) -> Option<usize> {
    let module = module.trim();
    if !module.is_empty() {
        if let Some(i) = bindings.iter().position(|b| rule_modules(&b.rule_module).iter().any(|m| m == module)) {
            return Some(i);
        }
    }
    bindings
        .iter()
        .enumerate()
        .filter(|(_, b)| b.rule_module.trim().is_empty() && in_module(source, &b.path))
        .max_by_key(|(_, b)| b.path.len())
        .map(|(i, _)| i)
}

/// Controller files of the project, by the host's text search (no plugin
/// CPU); every Java source when the search isn't available or overflows.
fn controller_files(project: &Project, root: &str) -> Vec<String> {
    let query = TextQuery {
        pattern: r"@(RestController|Controller|FeignClient|Path)\b".into(),
        regex: true,
        case_sensitive: true,
        whole_word: false,
        include: vec!["**/*.java".into()],
        exclude: Vec::new(),
    };
    let mut files: Vec<String> = match project.search_text(&query, 10_000) {
        Ok(found) if !found.limit_hit => found.matches.iter().map(|m| relative_to_root(root, &m.location.path)).collect(),
        _ => project
            .find_files("**/*.java", MAX_FILES)
            .unwrap_or_default()
            .iter()
            .map(|p| relative_to_root(root, p))
            .collect(),
    };
    files.retain(|rel| rel.ends_with(".java") && is_doc_source(rel));
    files.sort();
    files.dedup();
    files
}

/// Endpoints of controller sources without resolving model types: only the
/// given files are visible to the scanner.
fn light_scan(files: &[String], texts: &HashMap<String, String>, book: &RuleBook) -> Vec<Endpoint> {
    scan_modules_scoped_rules(files, |rel| texts.get(rel).cloned(), &[String::new()], &[], book)
        .docs
        .into_iter()
        .next()
        .map(|doc| doc.endpoints)
        .unwrap_or_default()
}

/// Maven / Gradle modules from the build files.
fn code_modules(project: &Project, root: &str) -> Vec<CodeModule> {
    let mut build: Vec<(String, String)> = Vec::new();
    for pattern in ["**/pom.xml", "**/settings.gradle", "**/settings.gradle.kts"] {
        for path in project.find_files(pattern, 2000).unwrap_or_default() {
            let rel = relative_to_root(root, &path);
            if !is_doc_source(&rel) {
                continue;
            }
            if let Ok(text) = project.read_file(&path) {
                build.push((rel, text));
            }
        }
    }
    detect_modules(&build)
}
/* ---------- binding dialog ---------- */

impl Main {
    /// Opens the binding dialog on `group`; where the host can't open it (a
    /// timer call) a notification offers the same with a button.
    fn show_bind(&mut self, group: Option<String>, message: &str) {
        if self.open_bind(group.clone()).is_ok() {
            host::notify(NotificationLevel::Warning, TITLE, message);
            return;
        }
        let mut action = openidea_plugin::NotificationAction::new("绑定 Apifox 项目", "open-binding");
        action.argument = group;
        if host::notify_with_actions(NotificationLevel::Warning, TITLE, message, &[action]).is_err() {
            host::notify(NotificationLevel::Warning, TITLE, message);
        }
    }

    fn open_bind(&mut self, group: Option<String>) -> Result<(), Error> {
        self.bind_group = group;
        host::reveal_view(BIND_DIALOG)?;
        // Already open: point it at the new group.
        if let Some(key) = &self.bind_group {
            post(BIND_DIALOG, json!({ "t": "select", "key": key }));
        }
        Ok(())
    }

    /// The modules the dialog offers, with their current bindings: the
    /// Maven / Gradle modules, plus the `module` rule values the scan found.
    fn bind_init(&mut self, project: &Project) -> Value {
        let root = project.root().unwrap_or_default();
        let bindings = load_bindings(project, &root);
        let scan = self.scan.as_ref().filter(|s| s.root == root);
        let mut modules = match scan {
            Some(s) => s.modules.clone(),
            None => code_modules(project, &root),
        };
        if modules.is_empty() {
            let name = root.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or("项目").to_string();
            modules.push(CodeModule { path: String::new(), name });
        }
        let count = |key: &str| -> Value {
            match scan {
                Some(s) => json!(s.group_of.iter().filter(|gi| s.groups[**gi].key == key).count()),
                None => Value::Null,
            }
        };
        let mut groups: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for m in &modules {
            let key = format!("code:{}", m.path);
            if seen.insert(key.clone()) {
                let bound = bindings.iter().find(|b| b.rule_module.trim().is_empty() && b.path == m.path);
                groups.push(json!({ "key": key, "name": m.name, "kind": "code", "path": m.path, "count": count(&key), "binding": bound.map(Mapping::to_json) }));
            }
        }
        if let Some(s) = scan {
            for g in &s.groups {
                if !seen.insert(g.key.clone()) {
                    continue;
                }
                let (kind, path) = match g.key.split_once(':') {
                    Some(("rule", _)) => ("rule", ""),
                    Some((_, path)) => ("code", path),
                    None => ("code", ""),
                };
                let bound = if kind == "rule" {
                    bindings.iter().find(|b| rule_modules(&b.rule_module).contains(&g.name))
                } else {
                    bindings.iter().find(|b| b.rule_module.trim().is_empty() && b.path == path)
                };
                groups.push(json!({ "key": g.key, "name": g.name, "kind": kind, "path": path, "count": count(&g.key), "binding": bound.map(Mapping::to_json) }));
            }
        }
        // Bindings of `module` values the scan hasn't reached (yet).
        for b in &bindings {
            for value in rule_modules(&b.rule_module) {
                let key = format!("rule:{value}");
                if seen.insert(key.clone()) {
                    groups.push(json!({ "key": key, "name": value, "kind": "rule", "path": "", "count": Value::Null, "binding": b.to_json() }));
                }
            }
        }
        json!({ "t": "init", "groups": groups, "select": self.bind_group })
    }

    fn handle_bind(&mut self, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if event.closed() {
            self.bind_group = None;
            return Ok(());
        }
        let Some((t, msg)) = page_message(&event) else { return Ok(()) };
        let project = ctx.project().ok_or("请先打开一个 Java 项目")?;
        let root = project.root().unwrap_or_default();
        let server = server_base(&root);
        let num = |key: &str| msg.get(key).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
        match t.as_str() {
            "ready" => {
                post(BIND_DIALOG, self.bind_init(&project));
                self.post_projects(&server, false);
            }
            "reloadProjects" => self.post_projects(&server, true),
            "token" => {
                configure(ctx)?;
                self.post_projects(&server, true);
            }
            "project" => {
                if let Some(p) = num("project") {
                    if msg.get("reload").and_then(Value::as_bool).unwrap_or(false) {
                        self.ids.branches.remove(&p);
                        self.ids.modules.retain(|(pp, _), _| *pp != p);
                        self.ids.folders.retain(|(pp, _, _), _| *pp != p);
                    }
                    let branches = self
                        .ids
                        .branches
                        .entry(p)
                        .or_insert_with(|| match call_apifox(&apifox::branches_request(&p.to_string()), &server) {
                            Ok((status, text)) => apifox::parse_branches(status, &text),
                            Err(e) => Err(e.to_string()),
                        })
                        .clone();
                    match branches {
                        Ok(list) => {
                            let list: Vec<Value> = list
                                .iter()
                                .map(|b| json!({ "id": b.id, "name": b.name, "label": b.label(), "main": b.is_main }))
                                .collect();
                            post(BIND_DIALOG, json!({ "t": "branches", "project": p, "list": list }));
                        }
                        Err(e) => post(BIND_DIALOG, json!({ "t": "error", "scope": "branches", "project": p, "text": e })),
                    }
                }
            }
            "branch" => {
                if let (Some(p), Some(b)) = (num("project"), num("branch")) {
                    let main = msg.get("main").and_then(Value::as_bool).unwrap_or(false);
                    let branch = (!main).then_some(b);
                    let modules = self
                        .ids
                        .modules
                        .entry((p, b))
                        .or_insert_with(|| match call_apifox(&apifox::modules_request(&p.to_string(), branch), &server) {
                            Ok((status, text)) => apifox::parse_modules(status, &text),
                            Err(e) => Err(e.to_string()),
                        })
                        .clone();
                    match modules {
                        Ok(list) => {
                            let list: Vec<Value> = list.iter().map(|m| json!({ "id": m.id, "name": m.name })).collect();
                            post(BIND_DIALOG, json!({ "t": "modules", "project": p, "branch": b, "list": list }));
                        }
                        Err(e) => post(BIND_DIALOG, json!({ "t": "error", "scope": "modules", "project": p, "branch": b, "text": e })),
                    }
                }
            }
            "folders" => {
                if let (Some(p), Some(b)) = (num("project"), num("branch")) {
                    let m = num("module").unwrap_or(0);
                    let main = msg.get("main").and_then(Value::as_bool).unwrap_or(false);
                    let branch = (!main).then_some(b);
                    let module = (m > 0).then_some(m);
                    let (eps, _) = self
                        .ids
                        .folders
                        .entry((p, b, m))
                        .or_insert_with(|| {
                            (
                                load_folders(&server, &p.to_string(), module, branch, false),
                                load_folders(&server, &p.to_string(), module, branch, true),
                            )
                        })
                        .clone();
                    let list: Vec<Value> = eps.iter().map(|f| json!({ "id": f.id, "path": f.path })).collect();
                    post(BIND_DIALOG, json!({ "t": "folders", "project": p, "branch": b, "module": m, "list": list }));
                }
            }
            "unbind" => {
                let key = msg.get("key").and_then(Value::as_str).unwrap_or("").to_string();
                let draft = match key.split_once(':') {
                    Some(("rule", value)) => Mapping { rule_module: value.to_string(), ..Mapping::default() },
                    Some((_, path)) => Mapping { path: path.to_string(), ..Mapping::default() },
                    None => return Ok(()),
                };
                remove_binding(&root, &draft)?;
                self.bind_group = Some(key);
                post(BIND_DIALOG, self.bind_init(&project));
                let message = format!("已解除 {} 的绑定", draft.display());
                self.post_status(&message);
            }
            "save" => {
                let text = |key: &str| msg.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
                let key = text("key");
                let project_id = num("projectId").map(|v| v.to_string()).unwrap_or_default();
                if key.is_empty() || project_id.is_empty() {
                    post(BIND_DIALOG, json!({ "t": "error", "scope": "save", "text": "请选择源代码模块和 Apifox 项目" }));
                    return Ok(());
                }
                let (path, rule_module) = match key.split_once(':') {
                    Some(("rule", value)) => (String::new(), value.to_string()),
                    Some((_, path)) => (path.to_string(), String::new()),
                    None => (String::new(), String::new()),
                };
                let draft = Mapping { path: path.clone(), rule_module: rule_module.clone(), ..Mapping::default() };
                // Keep the options a previous binding of this module had.
                let mut row = stored_bindings(&root)
                    .into_iter()
                    .find(|b| b.same_key(&draft))
                    .unwrap_or(draft);
                let main = msg.get("branchMain").and_then(Value::as_bool).unwrap_or(true);
                row.enabled = true;
                row.name = text("name");
                row.project_id = project_id;
                row.project_name = text("projectName");
                row.branch_id = if main { None } else { num("branchId") };
                row.branch_name = if main { String::new() } else { text("branchName") };
                row.module_id = num("moduleId").filter(|v| *v > 0);
                row.module_name = text("moduleName");
                row.endpoint_folder_id = if main { num("folderId").filter(|v| *v > 0) } else { None };
                row.endpoint_folder_name = if row.endpoint_folder_id.is_some() { text("folderName") } else { String::new() };
                save_binding(&root, &row)?;
                post(BIND_DIALOG, json!({ "t": "saved" }));
                let message = format!("已绑定 {} → {}", row.display(), row.target());
                self.post_status(&message);
                host::notify(NotificationLevel::Info, TITLE, &message);
            }
            _ => {}
        }
        Ok(())
    }

    /// Every team with its projects, for the dialog's tree.
    fn post_projects(&mut self, server: &str, reload: bool) {
        if !host::secret_is_set(APIFOX_SECRET) {
            post(BIND_DIALOG, json!({ "t": "error", "scope": "projects", "token": true, "text": "还没有设置 Apifox 访问令牌" }));
            return;
        }
        let c = &mut self.ids;
        if reload {
            *c = IdCache::default();
        }
        if c.teams.is_none() {
            c.teams = Some(fetch_named(&apifox::teams_request(), server));
        }
        let teams = match c.teams.clone().unwrap_or(Ok(Vec::new())) {
            Ok(teams) => teams,
            Err(e) => {
                post(BIND_DIALOG, json!({ "t": "error", "scope": "projects", "text": e }));
                return;
            }
        };
        let mut out: Vec<Value> = Vec::new();
        for team in teams {
            let projects = c
                .projects
                .entry(team.id)
                .or_insert_with(|| fetch_named(&apifox::projects_request(&team.id.to_string()), server))
                .clone();
            let (list, error) = match projects {
                Ok(list) => (list.iter().map(|p| json!({ "id": p.id, "name": p.name })).collect::<Vec<_>>(), None),
                Err(e) => (Vec::new(), Some(e)),
            };
            out.push(json!({ "id": team.id, "name": team.name, "projects": list, "error": error }));
        }
        post(BIND_DIALOG, json!({ "t": "projects", "teams": out }));
    }
}

/* ---------- Apifox lists ---------- */

fn fetch_named(call: &apifox::ApiCall, server: &str) -> Result<Vec<apifox::Named>, String> {
    match call_apifox(call, server) {
        Ok((status, text)) => apifox::parse_named(status, &text),
        Err(e) => Err(e.to_string()),
    }
}

/* ---------- commands without view state ---------- */

fn project_document(ctx: &Invocation) -> Result<(Project, ApiDoc), Error> {
    let project = ctx.project().ok_or("请先打开一个 Java 项目再运行该命令")?;
    let root = project.root().unwrap_or_default();
    let files = project.find_files("**/*.java", MAX_FILES)?;
    let mut rels: Vec<String> = Vec::new();
    let mut locations: HashMap<String, String> = HashMap::new();
    for path in &files {
        let rel = relative_to_root(&root, path);
        if !is_doc_source(&rel) {
            continue;
        }
        locations.insert(rel.clone(), path.clone());
        rels.push(rel);
    }
    let book = rule_book(&project, &root, &[]);
    let doc = scan_modules_scoped_rules(
        &rels,
        |rel| locations.get(rel).and_then(|path| project.read_file(path).ok()),
        &[String::new()],
        &[],
        &book,
    )
    .docs
    .into_iter()
    .next()
    .expect("one document per module");
    if doc.endpoints.is_empty() {
        return Err("未找到 Spring Controller".into());
    }
    Ok((project, doc))
}

fn export(ctx: &Invocation) -> Result<Option<String>, Error> {
    let (project, doc) = project_document(ctx)?;
    let json = openapi::render(&doc);
    project.write_file(OPENAPI_PATH, &json)?;
    let message = format!("已导出 {} 个接口到 {OPENAPI_PATH}", doc.endpoints.len());
    host::notify(NotificationLevel::Info, TITLE, &message);
    Ok(Some(message))
}

fn export_yaml(ctx: &Invocation) -> Result<Option<String>, Error> {
    let (project, doc) = project_document(ctx)?;
    let json: Value = serde_json::from_str(&openapi::render(&doc)).map_err(|e| format!("生成 OpenAPI 失败：{e}"))?;
    let text = yaml::to_yaml(&json);
    project.write_file("docs/openapi.yaml", &text)?;
    let message = format!("已导出 {} 个接口到 docs/openapi.yaml", doc.endpoints.len());
    host::notify(NotificationLevel::Info, TITLE, &message);
    Ok(Some(message))
}

fn export_postman(ctx: &Invocation) -> Result<Option<String>, Error> {
    let (project, doc) = project_document(ctx)?;
    let text = postman::collection(&doc, "API 文档");
    project.write_file("docs/postman_collection.json", &text)?;
    let message = format!("已导出 {} 个接口到 docs/postman_collection.json", doc.endpoints.len());
    host::notify(NotificationLevel::Info, TITLE, &message);
    Ok(Some(message))
}

fn configure(ctx: &Invocation) -> Result<Option<String>, Error> {
    let _ = ctx;
    if host::secret_is_set(APIFOX_SECRET) {
        if host::confirm("重新设置 Apifox 访问令牌？", "选「是」可替换或删除已保存的令牌")? {
            if let Some(raw) = host::input("输入新的访问令牌（留空 = 删除）", None)? {
                let raw = raw.trim();
                if raw.is_empty() {
                    host::secret_delete(APIFOX_SECRET)?;
                } else {
                    let token = raw.strip_prefix("Bearer ").unwrap_or(raw).trim();
                    host::secret_set(APIFOX_SECRET, token)?;
                }
            }
        }
    } else if let Some(raw) = host::input("输入 Apifox 访问令牌（Apifox → 账号设置 → API 访问令牌）", None)? {
        let raw = raw.trim();
        if !raw.is_empty() {
            let token = raw.strip_prefix("Bearer ").unwrap_or(raw).trim();
            host::secret_set(APIFOX_SECRET, token)?;
        }
    }
    let message = if host::secret_is_set(APIFOX_SECRET) { "访问令牌已保存到系统钥匙串" } else { "未设置访问令牌" };
    host::notify(NotificationLevel::Info, TITLE, message);
    Ok(Some(message.to_string()))
}

/// Settings page action: reads the branch list of the first mapped project.
fn test_connection(ctx: &Invocation) -> Result<Option<String>, Error> {
    let project = ctx.project().ok_or("请先打开一个 Java 项目")?;
    let root = project.root().unwrap_or_default();
    if !host::secret_is_set(APIFOX_SECRET) {
        return Err("还没有设置访问令牌：点「设置访问令牌」".into());
    }
    let server = server_base(&root);
    let rows = load_bindings(&project, &root);
    let message = match rows.iter().find(|m| !m.project_id.is_empty()) {
        Some(m) => match call_apifox(&apifox::branches_request(&m.project_id), &server) {
            Ok((status, _)) if (200..300).contains(&status) => {
                format!("连接正常：{server}，项目 {} 的分支列表可读", m.project_id)
            }
            Ok((status, text)) => return Err(format!("连接失败：HTTP {status} {text}").into()),
            Err(e) => return Err(format!("连接失败：{e}").into()),
        },
        None => match call_apifox(&apifox::teams_request(), &server) {
            Ok((status, _)) if (200..300).contains(&status) => format!("连接正常：{server}，团队列表可读"),
            Ok((status, text)) => return Err(format!("连接失败：HTTP {status} {text}").into()),
            Err(e) => return Err(format!("连接失败：{e}").into()),
        },
    };
    host::notify(NotificationLevel::Info, TITLE, &message);
    Ok(Some(message))
}

fn ensure_token() -> Result<bool, Error> {
    if host::secret_is_set(APIFOX_SECRET) {
        return Ok(true);
    }
    let Some(raw) = host::input("首次同步需要 Apifox 访问令牌（Apifox → 账号设置 → API 访问令牌）", None)? else {
        return Ok(false);
    };
    let raw = raw.trim();
    let token = raw.strip_prefix("Bearer ").unwrap_or(raw).trim();
    if token.is_empty() {
        return Ok(false);
    }
    host::secret_set(APIFOX_SECRET, token)?;
    Ok(true)
}

fn call_apifox(call: &apifox::ApiCall, base: &str) -> Result<(u16, String), Error> {
    let url = rewrite_server(&call.url, base);
    let mut req = if call.method == "GET" {
        HttpRequest::get(&url)
    } else {
        HttpRequest::post(&url, call.body.clone().unwrap_or_default())
    };
    for (name, value) in &call.headers {
        req = req.header(name.as_str(), value.as_str());
    }
    req.timeout_ms = Some(30_000);
    let response = host::fetch(&req)?;
    Ok((response.status, response.text()))
}

fn load_folders(server: &str, project_id: &str, module: Option<u64>, branch: Option<u64>, schema: bool) -> Vec<apifox::Folder> {
    match call_apifox(&apifox::folders_request(project_id, module, branch, schema), server) {
        Ok((status, text)) => apifox::parse_folders(status, &text).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

/// Same marks the core uses to pick endpoint files.
fn is_endpoint_text(text: &str) -> bool {
    ["@RestController", "@Controller", "@RequestMapping", "@GetMapping", "@PostMapping", "@PutMapping", "@DeleteMapping", "@PatchMapping", "@FeignClient", "@Path"]
        .iter()
        .any(|m| text.contains(m))
}

/// Build output and tests are never API sources: skipping them keeps a big
/// monorepo (thousands of generated `.java`) inside the host CPU budget.
fn is_doc_source(path: &str) -> bool {
    let p = path.replace('\\', "/").to_ascii_lowercase();
    const SKIP: &[&str] = &["/target/", "/build/", "/out/", "/.git/", "/node_modules/", "/.idea/"];
    !SKIP.iter().any(|s| p.contains(s)) && !p.contains("/src/test/")
}

fn relative_to_root(root: &str, path: &str) -> String {
    let root = root.replace('\\', "/");
    let path = path.replace('\\', "/");
    let trimmed = root.trim_end_matches('/');
    let rel = if !trimmed.is_empty() { path.strip_prefix(trimmed).unwrap_or(&path) } else { &path };
    rel.trim_start_matches('/').to_string()
}

/* ---------- settings & storage ---------- */

/// `server` setting; a server saved by 0.12.0 and older is still honoured
/// while the setting keeps its default.
fn server_base(root: &str) -> String {
    let setting = host::setting("server")
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.as_str().map(|s| s.trim().trim_end_matches('/').to_string()))
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
    match setting {
        Some(s) if s != DEFAULT_SERVER => s,
        _ => {
            let saved = stored_value(&format!("apifox.server:{root}"));
            if saved.is_empty() { DEFAULT_SERVER.to_string() } else { saved }
        }
    }
}

fn rewrite_server(url: &str, base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.is_empty() || base == DEFAULT_SERVER {
        url.to_string()
    } else {
        url.replacen(DEFAULT_SERVER, base, 1)
    }
}
/// The project's bindings (plugin storage, saved by the binding dialog);
/// without any, the project's `.apifox-sync.json` and the 0.3.x settings.
/// Only enabled rows with a project.
fn load_bindings(project: &Project, root: &str) -> Vec<Mapping> {
    let mut out = stored_bindings(root);
    if out.is_empty() {
        out = sync_json_rows(project, root);
    }
    if out.is_empty() {
        out = migrate_legacy(root);
    }
    out.retain(|m| m.enabled && !m.project_id.is_empty());
    out
}

fn bindings_key(root: &str) -> String {
    format!("apifox.mappings:{root}")
}

/// What the binding dialog saved (0.12.0 kept its mapping rows here too).
fn stored_bindings(root: &str) -> Vec<Mapping> {
    match host::storage::get(&bindings_key(root)).ok().flatten() {
        Some(raw) => match serde_json::from_str::<Value>(&raw) {
            Ok(Value::Array(items)) => items.iter().map(mapping_from).collect(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    }
}

/// Drops the binding of `row`'s code module / `module` value.
fn remove_binding(root: &str, row: &Mapping) -> Result<(), Error> {
    let rows: Vec<Value> = stored_bindings(root).iter().filter(|b| !b.same_key(row)).map(Mapping::to_json).collect();
    host::storage::set(&bindings_key(root), &Value::Array(rows).to_string())
}

/// Adds or replaces the binding of `row`'s code module / `module` value.
fn save_binding(root: &str, row: &Mapping) -> Result<(), Error> {
    let mut rows = stored_bindings(root);
    match rows.iter_mut().find(|b| b.same_key(row)) {
        Some(existing) => *existing = row.clone(),
        None => rows.push(row.clone()),
    }
    let list: Vec<Value> = rows.iter().map(Mapping::to_json).collect();
    host::storage::set(&bindings_key(root), &Value::Array(list).to_string())
}

fn sync_json_rows(project: &Project, root: &str) -> Vec<Mapping> {
    let trimmed = root.trim_end_matches(['\\', '/']);
    project
        .read_file(&format!("{trimmed}/.apifox-sync.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.get("mappings").and_then(Value::as_array).map(|items| items.iter().map(mapping_from).collect()))
        .unwrap_or_default()
}

/// A string or number cell -> trimmed text.
fn cell(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// A row stored by 0.12.0 and older, or a `.apifox-sync.json` entry.
fn mapping_from(v: &Value) -> Mapping {
    Mapping {
        enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(true),
        name: text(v, "name"),
        path: text(v, "path"),
        project_id: cell(v, "projectId"),
        project_name: text(v, "projectName"),
        branch_id: v.get("branchId").and_then(Value::as_u64),
        branch_name: text(v, "branchName"),
        module_id: v.get("moduleId").and_then(Value::as_u64),
        module_name: text(v, "moduleName"),
        endpoint_folder_id: v.get("endpointFolderId").and_then(Value::as_u64),
        endpoint_folder_name: text(v, "endpointFolderName"),
        schema_folder_id: v.get("schemaFolderId").and_then(Value::as_u64),
        endpoint_mode: mode_or_default(text(v, "endpointMode")),
        schema_mode: mode_or_default(text(v, "schemaMode")),
        naming: text(v, "naming"),
        update_folder: v.get("updateFolder").and_then(Value::as_bool).unwrap_or(false),
        rule_module: text(v, "ruleModule"),
    }
}

/// One row from the 0.3.x single-project settings, so upgrades do not lose it.
fn migrate_legacy(root: &str) -> Vec<Mapping> {
    let project = stored_value(&format!("apifox.project_id:{root}"));
    if project.is_empty() {
        return Vec::new();
    }
    let json = |key: String| host::storage::get(&key).ok().flatten().and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let branch = json(format!("apifox.branch:{root}"));
    let module = json(format!("apifox.module:{root}:0"));
    vec![Mapping {
        name: root.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or("项目").to_string(),
        project_id: project,
        branch_id: branch.as_ref().and_then(|v| v.get("id")).and_then(Value::as_u64),
        branch_name: branch.as_ref().map(|v| text(v, "name")).unwrap_or_default(),
        module_id: module.as_ref().and_then(|v| v.get("id")).and_then(Value::as_u64),
        module_name: module.as_ref().map(|v| text(v, "name")).unwrap_or_default(),
        ..Mapping::default()
    }]
}

const NAMINGS: [(&str, &str); 7] = [
    ("保持原样", "original"),
    ("小驼峰", "camel"),
    ("大驼峰", "pascal"),
    ("下划线", "snake"),
    ("短横线", "kebab"),
    ("全小写", "flat"),
    ("全大写", "upper"),
];

/// Settings stores the label; older rows the value.
fn naming_value(label: &str) -> &'static str {
    NAMINGS
        .iter()
        .find(|(l, v)| *l == label || *v == label)
        .map(|(_, v)| *v)
        .unwrap_or("original")
}

const MODES: [(&str, &str); 4] = [
    ("智能合并", "AUTO_MERGE"),
    ("覆盖所有字段", "OVERWRITE_EXISTING"),
    ("不导入", "KEEP_EXISTING"),
    ("保留两者", "CREATE_NEW"),
];

fn mode_or_default(value: String) -> String {
    mode_value(&value).to_string()
}

fn mode_value(label: &str) -> &'static str {
    MODES
        .iter()
        .find(|(l, m)| *l == label || *m == label)
        .map(|(_, m)| *m)
        .unwrap_or("AUTO_MERGE")
}

fn stored_value(key: &str) -> String {
    host::storage::get(key).ok().flatten().unwrap_or_default().trim().to_string()
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}


/// The options every binding shares (Settings › Apifox Sync › 连接 › 公共选项):
/// overwrite behaviours, naming and moving changed endpoints' folders.
fn apply_common_options(row: &mut Mapping) {
    let value = |key: &str| host::setting(key).and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
    let text = |key: &str| value(key).and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
    row.endpoint_mode = mode_value(&text("endpointMode")).to_string();
    row.schema_mode = mode_value(&text("schemaMode")).to_string();
    row.naming = naming_value(&text("naming")).to_string();
    row.update_folder = value("updateFolder").and_then(|v| v.as_bool()).unwrap_or(false);
}
/// `.apifox-helper.properties` (and the legacy `.apifox-uploader.config`) of
/// the project: found by search, plus the root and the mapped directories.
fn rule_book(project: &Project, root: &str, dirs: &[String]) -> RuleBook {
    let mut configs: Vec<(String, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let trimmed = root.trim_end_matches(['\\', '/']).to_string();
    for name in apifox_core::rules::CONFIG_FILES {
        let mut candidates: Vec<String> = project
            .find_files(&format!("**/{name}"), 500)
            .unwrap_or_default()
            .iter()
            .map(|p| relative_to_root(root, p))
            .collect();
        candidates.push(name.to_string());
        for dir in dirs.iter().filter(|d| !d.is_empty()) {
            candidates.push(format!("{}/{name}", dir.trim_end_matches('/')));
        }
        for rel in candidates {
            if !is_doc_source(&rel) || !seen.insert(rel.clone()) {
                continue;
            }
            if let Ok(text) = project.read_file(&format!("{trimmed}/{rel}")) {
                configs.push((rel, text));
            }
        }
    }
    RuleBook::load(&configs, |rel| project.read_file(&format!("{trimmed}/{rel}")).ok())
}

fn rule_summary_text((files, skipped): (usize, usize)) -> String {
    match (files, skipped) {
        (0, _) => String::new(),
        (f, 0) => format!("；规则配置 {f} 个"),
        (f, s) => format!("；规则配置 {f} 个，跳过 {s} 条 groovy/js 脚本规则"),
    }
}

fn rule_modules(text: &str) -> Vec<String> {
    text.split([',', '，'])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `(directory, context-path)` pairs from Spring Boot config files.
fn context_paths(project: &Project, root: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for pattern in [
        "**/application.properties",
        "**/application.yml",
        "**/application.yaml",
        "**/bootstrap.properties",
        "**/bootstrap.yml",
        "**/bootstrap.yaml",
    ] {
        for path in project.find_files(pattern, 200).unwrap_or_default() {
            let Ok(text) = project.read_file(&path) else { continue };
            let Some(prefix) = read_context(&text) else { continue };
            let rel = relative_to_root(root, &path);
            let dir = rel.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
            if !out.iter().any(|(d, _)| d == &dir) {
                out.push((dir, prefix));
            }
        }
    }
    out
}

fn read_context(text: &str) -> Option<String> {
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("//") {
            continue;
        }
        for key in ["server.servlet.context-path", "server.context-path"] {
            if let Some(rest) = t.strip_prefix(key) {
                if let Some(value) = rest.trim_start().strip_prefix('=') {
                    let value = clean_value(value);
                    if !value.is_empty() {
                        return Some(value);
                    }
                }
            }
        }
        if let Some(rest) = t.strip_prefix("context-path:") {
            let value = clean_value(rest);
            if !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn clean_value(value: &str) -> String {
    value.trim().trim_matches('"').trim_matches('\'').to_string()
}

/// The context-path of the Spring config of the module holding `source`:
/// a config in `<module>/src/main/resources[/config]` (or anywhere in the
/// module) applies to the sources under `<module>`, the deepest module wins.
fn context_for(source: &str, contexts: &[(String, String)]) -> Option<String> {
    let mut best: Option<(usize, &str)> = None;
    for (dir, prefix) in contexts {
        let module = config_module(dir);
        if !in_module(source, module) {
            continue;
        }
        let depth = module.split('/').filter(|s| !s.is_empty()).count();
        if best.map(|(d, _)| depth > d).unwrap_or(true) {
            best = Some((depth, prefix));
        }
    }
    best.map(|(_, prefix)| prefix.to_string())
}

/// `demo-app/src/main/resources/config` -> `demo-app`.
fn config_module(dir: &str) -> &str {
    let dir = dir.trim_end_matches('/');
    match dir.find("/src/main/").or_else(|| dir.strip_prefix("src/main/").map(|_| 0)) {
        Some(i) => &dir[..i],
        None => dir,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use apifox_core::model::Endpoint;

    #[test]
    fn stored_bindings_round_trip() {
        let m = Mapping {
            name: "demo-app".into(),
            path: "demo-app".into(),
            project_id: "1000001".into(),
            project_name: "示例项目".into(),
            module_id: Some(5),
            module_name: "默认模块".into(),
            endpoint_folder_id: Some(9),
            endpoint_folder_name: "大屏".into(),
            naming: "camel".into(),
            ..Mapping::default()
        };
        let back = mapping_from(&m.to_json());
        assert_eq!(back, m);
        assert_eq!(back.target(), "示例项目 (1000001) · (主分支) · 默认模块 · 大屏");
        assert!(back.same_key(&Mapping { path: "demo-app".into(), ..Mapping::default() }));
        assert!(!back.same_key(&Mapping { path: "demo-app".into(), rule_module: "事件".into(), ..Mapping::default() }));
    }

    fn ep(path: &str, module: &str, source: &str, line: u32) -> Endpoint {
        Endpoint {
            method: "GET".into(),
            path: path.into(),
            tag: "Tag".into(),
            summary: String::new(),
            description: String::new(),
            operation_id: String::new(),
            params: Vec::new(),
            body: None,
            responses: Vec::new(),
            deprecated: false,
            line,
            source: source.into(),
            module: module.into(),
            folder: Some(" 大屏 / 事件 ".into()),
            tags: None,
            status: None,
            prefixed: false,
        }
    }

    #[test]
    fn rule_module_binding_wins_then_the_deepest_code_module() {
        let bindings = vec![
            Mapping { path: String::new(), project_id: "1".into(), ..Mapping::default() },
            Mapping { path: "eco".into(), project_id: "2".into(), ..Mapping::default() },
            Mapping { rule_module: "事件, 大屏".into(), project_id: "3".into(), ..Mapping::default() },
        ];
        assert_eq!(binding_for(&bindings, "大屏", "eco/src/A.java"), Some(2));
        // An unbound `module` value falls back to the code module.
        assert_eq!(binding_for(&bindings, "空气", "eco/src/A.java"), Some(1));
        assert_eq!(binding_for(&bindings, "", "other/src/B.java"), Some(0));
        assert_eq!(binding_for(&bindings[1..2], "", "other/src/B.java"), None);
    }

    fn scanned() -> Main {
        let mut scan = Scan {
            root: "/p".into(),
            endpoints: Vec::new(),
            group_of: Vec::new(),
            groups: Vec::new(),
            modules: vec![
                CodeModule { path: "eco".into(), name: "eco".into() },
                CodeModule { path: "sys".into(), name: "sys".into() },
            ],
            book: RuleBook::default(),
            contexts: vec![("sys/src/main/resources".into(), "/sys".into())],
            files: vec!["a".into(), "b".into()],
            next: 2,
            rules: (0, 0),
            timeout_ms: None,
        };
        scan.add(vec![
            ep("/a/list", "", "eco/src/main/java/com/acme/AController.java", 10),
            ep("/a/info", "事件", "eco/src/main/java/com/acme/AController.java", 20),
            ep("/b", "", "sys/src/main/java/com/acme/BController.java", 5),
        ]);
        Main { version: 1, scan: Some(scan), ..Main::default() }
    }

    #[test]
    fn scan_groups_by_module_rule_then_code_module() {
        let main = scanned();
        let scan = main.scan.as_ref().unwrap();
        let keys: Vec<&str> = scan.groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, vec!["code:eco", "rule:事件", "code:sys"]);
        assert_eq!(scan.group_of, vec![0, 1, 2]);
        // The context-path of the module's Spring config.
        assert_eq!(scan.endpoints[2].path, "/sys/b");
    }

    #[test]
    fn forgetting_a_file_keeps_groups_in_step() {
        let mut main = scanned();
        let scan = main.scan.as_mut().unwrap();
        scan.forget(&["eco/src/main/java/com/acme/AController.java".to_string()].into_iter().collect());
        assert_eq!(scan.endpoints.len(), 1);
        assert_eq!(scan.group_of, vec![2]);
    }

    #[test]
    fn upload_plan_groups_by_binding_and_lists_unbound_modules() {
        let main = scanned();
        let bindings = vec![Mapping { path: "eco".into(), project_id: "2".into(), ..Mapping::default() }];
        let (plan, unbound) = main.plan(&bindings, &[0, 1, 2]);
        assert_eq!(plan.into_iter().collect::<Vec<_>>(), vec![(0, vec![0, 1])]);
        assert_eq!(unbound, vec!["code:sys".to_string()]);
    }

    #[test]
    fn panel_rows_are_compact_and_keyed() {
        let main = scanned();
        assert_eq!(
            main.rows(1)[0],
            json!(["GET", "/a/info", "/a/info", 1, "eco/src/main/java/com/acme/AController.java", "大屏/事件", 20])
        );
        let ep = &main.scan.as_ref().unwrap().endpoints[1];
        assert_eq!(endpoint_key(ep), "eco/src/main/java/com/acme/AController.java#20#GET#/a/info");
        assert_eq!(main.index_of_key("eco/src/main/java/com/acme/AController.java#20#GET#/a/info"), Some(1));
        assert!(main.scan_status().contains("3 个接口"));
    }

    #[test]
    fn context_path_only_applies_inside_its_module() {
        let contexts = vec![
            ("sys/src/main/resources".to_string(), "/sys".to_string()),
            ("eco/biz/src/main/resources/config".to_string(), "/eco".to_string()),
            ("src/main/resources".to_string(), "/root".to_string()),
        ];
        assert_eq!(context_for("sys/src/main/java/A.java", &contexts).as_deref(), Some("/sys"));
        assert_eq!(context_for("eco/biz/src/main/java/A.java", &contexts).as_deref(), Some("/eco"));
        assert_eq!(context_for("eco/api/src/main/java/A.java", &contexts).as_deref(), Some("/root"));
        assert_eq!(context_for("eco/api/src/main/java/A.java", &contexts[..2]), None);
    }

    #[test]
    fn module_of_picks_the_deepest() {
        let modules = vec![
            CodeModule { path: String::new(), name: "acme".into() },
            CodeModule { path: "demo-app".into(), name: "demo-app".into() },
        ];
        assert_eq!(module_of(&modules, "demo-app/src/A.java").unwrap().name, "demo-app");
        assert_eq!(module_of(&modules, "other/src/A.java").unwrap().name, "acme");
    }

    #[test]
    fn light_scan_needs_only_the_controller() {
        let text = "package com.acme;\n@RestController\n@RequestMapping(\"/a\")\npublic class A {\n    /** 列表 */\n    @GetMapping(\"/list\")\n    public R<FarmVO> list(FarmQuery q) { return null; }\n}\n";
        let mut texts = HashMap::new();
        texts.insert("eco/src/main/java/com/acme/A.java".to_string(), text.to_string());
        let eps = light_scan(&["eco/src/main/java/com/acme/A.java".to_string()], &texts, &RuleBook::default());
        assert_eq!(eps.len(), 1);
        assert_eq!((eps[0].method.as_str(), eps[0].path.as_str(), eps[0].line), ("GET", "/a/list", 7));
    }

    fn running_upload(jobs: usize) -> Upload {
        Upload {
            root: "/project".into(),
            jobs: (0..jobs)
                .map(|i| UploadJob {
                    binding: Mapping::default(),
                    files: vec![format!("A{i}.java")],
                    keys: [format!("k{i}")].into_iter().collect(),
                })
                .collect(),
            next: 0,
            java: Vec::new(),
            book: RuleBook::default(),
            contexts: Vec::new(),
            timeout_ms: None,
            total: jobs,
            sent: 0,
            created: 0,
            updated: 0,
            failed: 0,
            problems: Vec::new(),
            unbound: Vec::new(),
        }
    }

    #[test]
    fn upload_shows_progress_then_one_balloon() {
        let mock = openidea_plugin::mock::MockHost::install();
        let mut main = Main { upload: Some(running_upload(4)), ..Main::default() };
        main.upload.as_mut().unwrap().next = 2;
        main.show_upload_progress();
        let item = mock.status_items().get(UPLOAD_STATUS).cloned().expect("progress item");
        assert_eq!(item.text, "Apifox 上传 ▰▰▰▰▰▱▱▱▱▱ 2/4 批");
        assert!(mock.notifications().is_empty());
        main.upload.as_mut().unwrap().created = 3;
        main.finish_upload(None);
        assert!(mock.status_items().get(UPLOAD_STATUS).is_none());
        let shown = mock.notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].level, NotificationLevel::Info);
        assert!(shown[0].body.starts_with("上传完成：4 个接口，新建 3，更新 0"), "{}", shown[0].body);
    }

    #[test]
    fn upload_errors_end_in_one_error_balloon() {
        let mock = openidea_plugin::mock::MockHost::install();
        let mut up = running_upload(3);
        up.sent = 1;
        up.failed = 1;
        up.problems.push("eco：导入失败：401".into());
        let mut main = Main { upload: Some(up), ..Main::default() };
        main.finish_upload(Some("项目已关闭，上传中止".into()));
        assert!(main.upload.is_none());
        let shown = mock.notifications();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].level, NotificationLevel::Error);
        assert_eq!(
            shown[0].body,
            "上传中断：已发送 1/3 个接口，新建 0，更新 0，失败 1\n✘ 项目已关闭，上传中止\n✘ eco：导入失败：401"
        );
    }

    #[test]
    fn gutter_buttons_sit_on_handler_lines() {
        let mut main = Main::default();
        let doc = Document {
            path: "/p/eco/src/A.java".into(),
            language: "java".into(),
            version: 1,
            text: "@RestController\n@RequestMapping(\"/a\")\npublic class A {\n    /** x */\n    @GetMapping(\"/list\")\n    public R<?> list() { return null; }\n    public void helper() {}\n}\n".into(),
        };
        let actions = main.gutter_actions(&doc);
        // Only the bookmark-like locate button; uploading is from the panel.
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].line, 5);
        assert_eq!(actions[0].command, "reveal-endpoint");
        assert_eq!(actions[0].argument.as_deref(), Some("/p/eco/src/A.java|6"));
    }
}

register_plugin!(Main, views, language_features);
