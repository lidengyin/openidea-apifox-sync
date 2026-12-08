# Apifox Sync for OpenIDEA

读 Spring Controller 源码 → 生成 OpenAPI 3.0.3 → 调 Apifox `import-openapi` 导入项目。
不启动服务、不依赖 Swagger，源码改完即可同步。

方案与取舍见根目录 `Apifox插件实现方案.md`。

## 改造说明（0.11.3 → 0.14.9）

在 0.11.3 的基础上做了以下改造，细节见下文各章节与 `plugin.toml` 的 change-notes。

- **支持 Apifox Helper 官方规则**：读取 `.apifox-helper.properties`（含多模块、按代码模块生效），
  支持 `module`、`folder.name`、`api.name`/`api.tags`、`ignore`、`enum.*`、`json.rule.*`、
  `method.additional.header`、`http.timeOut` 等，新增 `core/src/rules.rs`。
- **右侧「接口预览」**：替换原「Apifox ID 查询」视图，展示当前代码项目扫描到的接口
  （模块 › 控制器 › 目录 › 接口），支持搜索、展开/折叠、单个接口 / 目录 / 模块上传、
  ⌘C / Ctrl+C 复制、每行固定「跳转到代码」按钮。
- **「绑定 Apifox 项目」对话框**：左侧团队 › 项目树，右侧选择代码模块、分支、模块、上传目录；
  上传未绑定的模块时自动打开。绑定按项目保存在插件存储中，设置页去掉全局「映射」，
  覆盖策略、参数命名等抽成所有绑定共用的「常规」选项。
- **编辑器行号槽**：每个接口方法一个类似书签的定位按钮，点击跳到接口预览中对应的接口（不上传）。
- **大项目分批**：扫描与上传按定时器分批执行，避免单次调用超出 CPU 预算；
  每批上传开启后台任务，导入请求可用 60 秒（修复 `operation timed out`）。
- **上传反馈**：不再打开「输出」面板；状态栏与接口预览底部显示进度，每次上传结束只弹一个气球，
  有错误时为错误气球并逐条列出。
- **图标**：插件与行号按钮改为 Apifox 风格图标。

## 结构

```
plugin.toml       清单：能力、命令、视图、对话框、设置页、行号槽按钮、右键菜单
src/lib.rs        插件壳：分批扫描 / 接口预览 / 绑定 / 分批上传 / 进度与通知
web/endpoints.html  右侧「接口预览」页面
web/bind.html       「绑定 Apifox 项目」对话框页面
settings/connection.json  设置页「常规」（服务器地址、公共上传选项）
icons/locate.svg  编辑器行号旁的定位按钮图标
core/             纯 Rust 核心（无 host 调用，独立可测）
  src/java.rs     文本扫描：类、注解、方法、字段、Javadoc 与 ///
  src/spring.rs   Spring 注解 → Endpoint / JSON Schema
  src/rules.rs    Apifox Helper 规则（.apifox-helper.properties）解析与匹配
  src/openapi.rs  OpenAPI 3.0.3 渲染
  src/apifox.rs   导入请求（含分支/模块）+ 分支/模块列表 + counters 解析
  src/bin/apifox_gen.rs   CLI：目录 → OpenAPI
  tests/          集成测试（含规则扫描 rules_scan.rs）
```

## 绑定（模块 → Apifox 项目）

「**绑定 Apifox 项目**」对话框（接口预览工具栏的链接图标、右键菜单、项目视图右键 `Apifox Sync`、
设置页按钮都能打开；上传时模块没有绑定会自动弹出）：

- 左侧：团队 › 项目（显示项目 ID），可搜索、刷新。
- 右侧：**源代码 › 模块**（`pom.xml` / `settings.gradle` 检测到的代码模块，以及规则 `module` 的值）；
  **Apifox › 分支/版本、模块**（默认「(默认模块)」，导入时不带 moduleId；下拉显示 ID）；
  **指定上传目录**（默认根目录，非主分支只能上传到根目录）。
- 绑定只属于当前项目，保存在插件存储里；同一模块再次绑定会覆盖。对话框下方列出当前项目全部已绑定模块，
  点一行即可修改，「解除绑定」需连点两次确认。没有任何绑定时仍读取项目根的 `.apifox-sync.json`。

上传时每个接口这样找绑定：规则 `module` 有绑定就用它，否则用接口所在最深的已绑定代码模块。
有模块没有绑定时会打开对话框并选好该模块（后台步骤里改为带「绑定 Apifox 项目」按钮的通知）。

设置 › 插件 › Apifox Sync › **常规**：Apifox 服务器地址（公网 SaaS 默认 `https://api.apifox.com`）；
上传选项（接口/数据模型覆盖策略、参数命名、覆盖时同步更新接口目录，所有绑定共用）；
按钮「设置访问令牌」（存系统钥匙串，插件读不到明文）、「测试连接」、「绑定 Apifox 项目」、「打开接口预览」。
设置页不放映射：IDE 设置固定有全局层，插件无法隐藏。

## 界面

- **右侧「接口预览」**：`接口数: N` › 模块（规则 `module` 的值，否则代码模块）› 控制器（类全名）›
  目录（`folder.name` 规则）› 接口（请求方法 + 名称，右侧「路径」列）。只展示扫描结果，不显示属于哪个项目。
  - 工具栏：刷新、搜索、全部展开、全部折叠、上传选中（接口 / 目录 / 控制器 / 模块 / 全部）、绑定、设置。
  - 每个接口行最前面固定一个「跳转到代码」按钮（双击行、Enter 同样跳转）。
  - 复制：选中行按 ⌘C / Ctrl+C 复制接口路径（目录、模块复制名称）；右键可复制路径、名称、「方法 路径」（需要可选权限「剪贴板」）。
  - 右键：上传到 Apifox、复制、绑定 Apifox 项目、展开全部子项；根节点右键可「上传全部」「重新扫描」。
  - 大项目分批扫描（先用 IDE 文本搜索找 Controller 文件，每批一次调用、只解析 Controller），根节点显示扫描进度。
  - 键盘：↑↓ 移动，←→ 折叠/展开，Enter 打开。
- **编辑器行号槽**：每个接口方法有一个类似书签的「在接口预览中定位」按钮（Apifox 样式图标）（先重新解析该文件，展开接口预览树、选中并高亮该接口），不会上传。
- **导入结果**：上传按绑定、每 80 个 Controller 文件一批在后台进行，不打开「输出」面板。上传中在 IDE 底部状态栏显示进度
  （`Apifox 上传 ▰▰▱▱ 2/4 批`，点击打开接口预览），接口预览底部同步显示；每次上传只在结束时弹出一个气球：成功为信息气球（自动消失），
  有失败、Apifox 未导入或中断时为错误气球（保留到手动关闭）并逐条列出错误；每批明细（含 Apifox 返回全 0 时的请求选项与原始响应）写入 IDE 日志。

另外自动处理：Spring / JAX-RS / Feign 注解、Swagger 2/3 注解、`@module`/`@ignore`、
`@JsonProperty/@JSONField/@SerializedName` 改名、`@Size/@Min/@Max/@Pattern/@Email` 约束、
枚举常量、`server.servlet.context-path`、按类型生成示例值。

## 同步范围与目录

- **只同步选中的 Controller/目录**：在项目视图右键某个 `.java` 或目录 → `Apifox Sync › 同步接口到 Apifox`，
  只导出这次选中文件里的接口（类型仍按全项目解析），按各自的绑定上传。
- **tag 名称**：方法 `@module` → 类 `@module` → Swagger `@Tag(name=…)` / `@Api(tags=…)` → Controller 类名；tag 用于接口分组，不决定目录。
- **目录**：没有 `.apifox-helper.properties` 时不写 `x-apifox-folder`，接口进绑定里「指定上传目录」选的目录（默认根目录）；
  配置了规则时按 `folder.name` 写 `x-apifox-folder`（见下文规则章节）。
- 已经导入到根目录的接口要挪进目录：绑定里「指定上传目录」选好目录，并在设置 › 常规勾选「覆盖时同步更新接口目录」再同步一次
  （对应 `updateFolderOfChangedEndpoint`）。
## Apifox Helper 规则（.apifox-helper.properties）

兼容 IDEA 版 Apifox Helper 的项目内配置：项目根、各模块根目录的 `.apifox-helper.properties`
（旧名 `.apifox-uploader.config`）都会读取，扫描某个源文件时就近的配置优先，再依次叠加上级目录的配置。
没有任何配置文件时，导出结果与之前版本完全一致。

- **语法**：`#tag`（Javadoc 标签）、`@注解`（取 value/位置参数）、`@注解#属性`、`!` 取反、字面量、
  `key[filter]=value`（filter 同样支持以上写法，或直接写类全名）、`${变量}`、`\` 续行、```` ``` ```` 多行块、
  `properties.additional=${module_path}/src/main/resources/application.yml`（读取 Spring 配置作为变量）、
  旧规则名（`api.tag`、`method.doc`、`param.default.value`、`json.rule.field.name` 等）。
- **不执行脚本**：`groovy:` / `js:` 规则（值或 filter）以及只能用脚本表达的回调（`api.*.parse.*`、
  `json.*.parse.*`、`export.after`、`http.call.*`）、`field.order.with`、`method.request/response.replace`、
  `field.schema.permit.null`、`mdoc.*` 不生效；跳过的条数显示在接口面板状态栏。
- **支持的规则**：

| 范围 | 规则 |
| --- | --- |
| 基础 | `ignore`、`module`、`folder.name`（写入 `x-apifox-folder`；先方法后类，都没有时取 Controller 注释标题，否则类名）、`class.prefix.path` |
| API | `api.name`、`api.tags`（数组注解值拆成多个标签，`api.tags.delimiter`）、`api.status`（`x-apifox-status`）、`method.description`、`method.default.http.method`、`method.defaultContentType`、`method.additional.header`、`method.additional.param`、`method.return`（支持 `{@link}`，`R`/`Result` 等包装仍会去除）、`method.return.main`（去包装后无需处理）、`method.return.body.type`、`path.multi` |
| 参数 | `param.ignore`、`param.required`、`param.defaultValue`、`param.description`、`param.type`（body/form/query） |
| 字段 | `field.name`、`field.ignore`、`field.required`、`field.description`、`field.defaultValue`、`field.example`、`field.mock`（`x-apifox-mock`，`field.mock.resolveProperty`）、`field.order`、`field.schema.title/min.length/max.length/format/pattern/const/read.only/write.only`、`constant.field.ignore`（静态字段本就不导出） |
| 枚举 | 字段 `@see 枚举` / `{@link 枚举}`：`enum.use.custom`、`enum.use.by.type`（未配置时按官方推荐视为 true）、`enum.use.ordinal`、`enum.use.name`；枚举类型字段：`json.rule.enum.convert`（`~#field`）；输出 `enum` + `x-apifox-enum` |
| JSON | `json.rule.convert`（类全名，不支持 `#regex:`）、`json.rule.class.description` |
| 其他 | `auto.format.url`、`http.timeOut`（根目录配置，导入请求超时） |

- **module → 项目**：与官方一致，`module` 用来决定导入到哪个 Apifox 项目：在绑定对话框的「模块」里选这个
  module 值并绑定项目；没有绑定的 module 值按接口所在的代码模块的绑定上传。
  `.apifox-sync.json` 里对应 `ruleModule`。

## 服务器、导出与配置

- **服务器地址**：设置 › Apifox Sync › 连接 填写；所有请求改走该地址。
  自定义域名首次请求会触发宿主 `net:ask` 授权。「测试连接」读一次分支（或团队）列表验证令牌与网络。
- **导出**：`导出 OpenAPI YAML` → `docs/openapi.yaml`；`导出 Postman Collection` →
  `docs/postman_collection.json`（命令面板或项目视图右键）。
- **配置即代码**：项目根放 `.apifox-sync.json`：
  `{"mappings":[{"name":"saas-erp","path":"saas-erp","projectId":"8957701","branchId":1,"moduleId":2,"ruleModule":""}]}`
  ，当前项目没有任何绑定时使用。
- **测试连接**：设置 › 常规 页按钮，用当前服务器 + 令牌读第一个绑定项目的分支列表（没有绑定时读团队列表）。

## 已验证

```sh
cd core
cargo test                     # 22 单测 + 19 端到端，全绿
cargo run -- tests/fixtures --json out/openapi.json --project 3760990 --branch 4321 --module 77
```

`out/openapi.json` 是可直接导入 Apifox 的文档；`--project/--branch/--module` 会打印将要发送的请求
（含 `Bearer {{secret:apifox_token}}` 占位符，不会包含真实令牌）。

## 已验证：编译 + check

```text
$ rustup target add wasm32-wasip2          # 本机已装
$ cargo build --release --target wasm32-wasip2
   Finished `release` profile
$ cp target/wasm32-wasip2/release/openidea_plugin_lidengyin_apifox_sync.wasm dist/plugin.wasm
$ openidea-plugin check .
lidengyin.apifox-sync 0.11.3 — Apifox Sync
  code: dist/plugin.wasm (605.9 KiB, plugin API 1.9)
  categories: frameworks, tools
  contributes 5 × commands
  contributes 5 × menus
  contributes 1 × secrets
  contributes 3 × views
  capability project.write (required, High risk): Create and change files in the open project
  capability net:api.apifox.com (required, Medium risk): Connect to api.apifox.com (from the machine the project is on)
  capability net:ask (required, Medium risk): Ask to connect to a host that is not on the list the first time it tries; you allow or refuse each host, and can revoke the allowed ones
  capability secrets (required, Medium risk): Store secrets in the system keychain
  capability project.read (required, Low risk): Read files in the open project
  capability storage (required, Low risk): Store its own data
ok
```

`dist/` 不入库（`.gitignore`）；分发用签名包 `dist/lidengyin.apifox-sync-<ver>.oiplugin`，
安装时齿轮菜单选「从插件包文件安装…」（「从磁盘安装插件…」是文件夹选择器，只认含 `plugin.toml` 的目录）。

### 本机是怎么跑的（Windows 无官方 CLI）

release 只提供 `openidea-plugin-linux-x86_64.gz`，所以用 WSL 跑：

```sh
# WSL 内
gunzip -kf openidea-plugin.gz && chmod +x openidea-plugin
./openidea-plugin --version        # openidea-plugin 0.1.46 (plugin API 1.9.0)
cd /mnt/c/.../apifox-openidea && ./openidea-plugin check .
```

### SDK 依赖

`Cargo.toml` 里是 git tag `v0.1.46`。本机 `git clone github.com` 不通，验证时用源码包 + path patch：

```sh
curl -L https://codeload.github.com/l0ng-ai/openidea/tar.gz/refs/tags/v0.1.46 | tar -xz -C vendor
cargo build --release --target wasm32-wasip2 \
  --config 'patch."https://github.com/l0ng-ai/openidea".openidea-plugin.path="vendor/openidea-0.1.46/sdk/rust/openidea-plugin"'
```

`core/` 有自己的 `[workspace]`，插件根用 `exclude = ["core"]` 隔开——核心可在没有 SDK 的情况下单独 `cargo test`。

## 能力与用途

| 能力 | 用途 |
| --- | --- |
| `project.read` | 扫 `.java` 源码 |
| `project.write` | 只用于导出 `docs/openapi.json` |
| `storage` | 每个 IDE 项目记住自己的 Apifox 项目 ID |
| `secrets` | 令牌存系统钥匙串；插件只判断"是否已填"，请求头由宿主替换 |
| `net:api.apifox.com` | 仅在执行同步时发一次导入请求 |

## 已知限制

- 支持 Java（Spring MVC / JAX-RS / Feign 接口）与 Swagger 2/3 注解；**Kotlin/KDoc 未支持**（需独立的 Kotlin 解析器）。
- 类型解析基于**项目源码**：跨模块 DTO 已支持（全项目建索引，即使只同步一个模块）；
  项目外（JAR 依赖里的类）仍退化成 `{}`，需要精确模式（ASM 辅助进程）。
- 只删除不了的远端接口：覆盖策略选「保留两者/不导入」时本来就不删；要同步删除需 `deleteUnmatchedResources`，故意没开。
- 目录导入填的是 Apifox 目录 ID（界面里复制），没有目录树选择器；团队/项目树选择也未做。
- `context-path` 只读项目内的 `application.*` / `bootstrap.*`；Nacos/Apollo 等配置中心里的值读不到。
- 分支/模块列表用的是 Apifox 客户端内部 API（与官方 CLI 相同），不在开放 API 文档内；
  拿不到时降级主分支并提示，不会静默导错分支。
- 一个代码模块（或 module 值）只绑定一个「Apifox 项目 + 分支 + 模块」组合。
- 未做：Actuator 端点、YApi 导出、接口调试（Fast Request）、Groovy/JS 规则引擎、上传前拉取远端最新数据、
  代理/日志级别/字符集设置（代理由 IDE 统一处理）、真正的增量上传。

## 响应显示 `No schema defined` / 示例 null？

说明该接口的返回类型没有被解析成 schema，Apifox 只能显示空对象。按顺序排查：

1. 返回类型是否在**项目源码**里：跨模块可以，JAR 里的类不行；
2. 泛型外层是不是项目自定义包装类：`R<T>/Result<T>/ApiResponse<T>` 等能自动解包，
   其他命名需要加进 `spring.rs` 的 `WRAPPERS`；
3. 用 CLI 单独验证：
   `cargo run -- <项目根> --code-module <模块路径> --json out.json`，
   看 `paths.<path>.post.responses.200.content.application/json.schema` 是 `$ref` 还是 `{}`。