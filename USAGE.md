# Apifox Sync 使用说明（发给同事版）

把 Spring Controller 源码直接生成 OpenAPI 3.0.3 并导入 Apifox：
不启动服务、不依赖 Swagger，改完源码即可同步。

- 插件 id：`lidengyin.apifox-sync`
- 版本：`0.11.3`
- 要求：OpenIDEA **0.1.46 及以上**（`plugin.toml` 声明 `engines.openidea = "^1.9"`）
- 安装包：`dist/lidengyin.apifox-sync-0.11.3.oiplugin`（约 232 KiB，已签名，内含 wasm）
- sha256：`df16ceca7c47cc43068af957e5acb4d5c640c8890d9e3e1424cc5f68d3770986`

用的人**不需要** Rust、Node、WSL 环境——插件是编译好的 wasm，装完即用。

> 上面的版本与安装包是已发布的 0.11.3。下文「首次配置」「日常使用」已按 0.14.x 更新
> （改造内容见 `README.md`「改造说明」）；0.14.x 需要 OpenIDEA 0.1.58 及以上（`engines.openidea = "^1.21"`），
> 还没有发布签名安装包。

---

## 一、安装（约 2 分钟）

1. 打开 OpenIDEA（0.1.46+）。
2. `Settings › Plugins` → 齿轮菜单 → **从插件包文件安装…** → 选 `lidengyin.apifox-sync-0.11.3.oiplugin`。
   （不要选「从磁盘安装插件…」，那是文件夹选择器，只认含 `plugin.toml` 的目录。）
3. 弹出权限清单时同意：

   | 能力 | 用途 |
   | --- | --- |
   | `project.read` | 扫 `.java` 源码 |
   | `project.write` | 只用于导出 `docs/openapi.yaml/json`、Postman Collection |
   | `storage` | 每个项目记住自己的绑定 |
   | `secrets` | 令牌存系统钥匙串；插件只判断"是否已填"，请求头由宿主替换 |
   | `net:api.apifox.com` | 同步时发一次导入请求（私有化部署另加自定义域名授权） |
   | `net:ask` | 首次连非白名单地址（如私有化部署）时弹一次授权 |

4. 装完右侧出现 **Apifox Sync** 工具窗（0.14.x 为「接口预览」）；没出现就重启 IDE。

> 目前未上架插件市场，安装包从 Release 下载：
> https://github.com/lidengyin/openidea-apifox-sync/releases/download/v0.11.3/lidengyin.apifox-sync-0.11.3.oiplugin
> 发布链路见 `PUBLISHING.md`。

---

## 二、首次配置

### 1. 申请 Apifox 访问令牌

Apifox → 头像 → 账号设置 → API 访问令牌 → 新建并复制。

### 2. 填服务器和令牌

设置 › 插件 › Apifox Sync › **常规**：

- 「服务器地址」默认公网 SaaS（`https://api.apifox.com`），私有化部署填自己的地址；
  自定义域名首次请求会触发宿主 `net:ask` 授权。
- 点 **设置访问令牌** 粘贴令牌（进系统钥匙串，插件本身读不到明文）。
- 点 **测试连接** 验证令牌与网络。
- 同一页的「上传选项」所有绑定共用：接口 / 数据模型覆盖策略、参数命名转换、覆盖时同步更新接口目录
  （`updateFolderOfChangedEndpoint`）。

### 3. 绑定代码模块到 Apifox 项目

打开 **「绑定 Apifox 项目」** 对话框（接口预览工具栏、项目视图右键 `Apifox Sync`、设置页按钮；
上传未绑定的模块时会自动弹出）：

1. 右侧 **源代码 › 模块**：`pom.xml` / `settings.gradle(.kts)` 检测到的代码模块，以及规则 `module` 的值。
2. 左侧选 **团队 › 项目**（可搜索、刷新）。
3. 右侧选 **分支 / 版本**、**模块**（「(默认模块)」= 导入时不带 moduleId），
   需要时勾 **指定上传目录** 选目录（默认根目录，非主分支只能上传到根目录）。
4. 点 **确定** 保存；对话框下方列出当前项目全部已绑定模块，点一行可修改，「解除绑定」连点两次确认。

绑定只属于当前项目，存在插件存储里；设置页不再有全局「映射」表格。
上传时每个接口先找规则 `module` 的绑定，否则用接口所在最深的已绑定代码模块。

### 4. 配置即代码（可选）

项目里还没有任何绑定时，会读取项目根的 `.apifox-sync.json`：

```json
{"mappings":[{"name":"saas-erp","path":"saas-erp","projectId":"8957701","branchId":1,"moduleId":2}]}
```

### 5. Apifox Helper 规则（可选）

项目里有 `.apifox-helper.properties` 时按官方规则解析（`module`、`folder.name`、`api.name`、`ignore`、`enum.*`、
`json.rule.*`、`method.additional.header`、`http.timeOut` 等），多模块项目按代码模块分别生效，详见 `README.md`。

---

## 三、日常使用

| 操作 | 入口 | 说明 |
| --- | --- | --- |
| 接口预览 | 右侧「接口预览」 | 当前代码项目扫描到的接口：模块 › 控制器 › 目录 › 接口；搜索、展开/折叠、⌘C / Ctrl+C 复制，每行最前面的按钮跳转到代码 |
| 上传 | 接口预览选中行（接口 / 目录 / 控制器 / 模块 / 全部）/ 项目视图右键 | 按各自的绑定分批上传；右键某个 `.java` 或目录时只上传选中范围内的接口（类型仍按全项目解析） |
| 进度与结果 | 底部状态栏 / 接口预览底部 | 状态栏显示 `Apifox 上传 ▰▰▱▱ 2/4 批`；结束时弹一个气球：成功自动消失，有错误时为错误气球并逐条列出 |
| 定位接口 | 编辑器行号旁的 Apifox 图标 | 跳到接口预览中对应的接口（不上传） |
| 导出 OpenAPI YAML | 命令面板 / 右键 | 写 `docs/openapi.yaml` |
| 导出 OpenAPI JSON | 命令面板 / 右键 | 写 `docs/openapi.json` |
| 导出 Postman Collection | 命令面板 / 右键 | 写 `docs/postman_collection.json` |

同步规则要点：

- **tag 名称**（接口分组）：方法 `@module` → 类 `@module` → Swagger `@Tag(name=)` / `@Api(tags=)` → Controller 类名。
- **目录**：没有 `.apifox-helper.properties` 时不写 `x-apifox-folder`，接口进绑定里选的上传目录，默认根目录；
  配置了规则时按 `folder.name` 写目录。已导到根目录的接口要搬进目录：绑定里选目录 + 勾「覆盖时同步更新接口目录」再同步一次。

支持范围：Spring MVC / JAX-RS / Feign、Swagger 2/3 注解、`@module`/`@ignore`、
`@JsonProperty/@JSONField/@SerializedName` 改名、`@Size/@Min/@Max/@Pattern/@Email` 约束、枚举常量、
`server.servlet.context-path`、按类型生成示例值。

---

## 四、想自己编译（开发者）

```sh
rustup target add wasm32-wasip2
cd apifox-openidea
cargo build --release --target wasm32-wasip2
cp target/wasm32-wasip2/release/openidea_plugin_acme_apifox_sync.wasm dist/plugin.wasm
sha256sum dist/plugin.wasm    # 与 target 产物一致才算对
```

自检（官方 CLI 只发 Linux 版，Windows 走 WSL）：

```sh
wsl -d Ubuntu-22.04
gunzip -kf openidea-plugin.gz && chmod +x openidea-plugin
cd /mnt/c/.../apifox-openidea && ./openidea-plugin check .
```

本地调试用 **Linked for development**：把插件目录写进
`%APPDATA%\ai.l0ng.openidea\plugins\links.json`：

```json
{ "paths": ["C:\\Users\\DELL\\Documents\\self\\openIdea_plugin\\apifox-openidea"] }
```

改完代码 **Reload** 才生效。若 `github.com` 不通，用 codeload 源码包 + path patch 指向本地 SDK：

```sh
curl -L https://codeload.github.com/l0ng-ai/openidea/tar.gz/refs/tags/v0.1.46 | tar -xz -C vendor
cargo build --release --target wasm32-wasip2 \
  --config 'patch."https://github.com/l0ng-ai/openidea".openidea-plugin.path="vendor/openidea-0.1.46/sdk/rust/openidea-plugin"'
```

测试：

```sh
cd core && cargo test --release    # 22 单测 + 19 端到端
```

---

## 五、已知限制

- 仅支持 Java（Spring MVC / JAX-RS / Feign）；**Kotlin/KDoc 不支持**。
- 类型解析基于**项目源码**：跨模块 DTO 可以，JAR 里的类退化成 `{}`。
- 远端已删除的接口不会被删（`deleteUnmatchedResources` 故意没开）。
- `context-path` 只读项目内 `application.*` / `bootstrap.*`，Nacos/Apollo 里的读不到。
- 分支/模块列表走 Apifox 客户端内部 API（与官方 CLI 相同），不在开放 API 文档内；
  拉不到时降级主分支并提示，不会静默导错分支。
- 一个代码模块只对应一个「项目 + 分支 + 模块」。
- 未做：Actuator、YApi 导出、接口调试、Groovy/JS 规则引擎、上传前拉远端最新数据、真正的增量上传。

---

## 六、常见问题

**Apifox 里显示 `No schema defined` / 示例是 null？**

按顺序排查：

1. 返回类型在**项目源码**里吗？跨模块可以，JAR 里的不行。
2. 泛型外层是不是自定义包装类？`R<T>` / `Result<T>` / `ApiResponse<T>` 能自动解包，
   其他命名要加进 `spring.rs` 的 `WRAPPERS`。
3. 用 CLI 定位：
   ```sh
   cargo run -- <项目根> --code-module <模块路径> --json out.json
   ```
   看 `paths.<path>.post.responses.200.content.application/json.schema` 是 `$ref` 还是 `{}`。

**提示 400105 / Client version too low？**
插件已带正确请求头（`X-Apifox-Cli-Version: 2.2.12` + `X-Apifox-Api-Version: 2026-05-28`）；
若仍出现，多为令牌无效（鉴权先于版本校验，先确认令牌）。

**同步后分支不对？**
打开「绑定 Apifox 项目」对话框重新选分支；拉不到列表会降级主分支并提示。

**改了代码但行为没变？**
Reload 插件（Linked for development 场景），或确认 `dist/plugin.wasm` 是最新构建（sha256 对比）。
