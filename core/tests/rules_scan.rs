//! Apifox Helper rules (`.apifox-helper.properties`) applied by the scanner.

use apifox_core::model::{ParamIn, Ty};
use apifox_core::rules::RuleBook;
use apifox_core::{openapi, scan_modules_scoped_rules};
use serde_json::Value;

const CONTROLLER: &str = r#"
package com.acme.demo.controller;

import com.acme.common.core.annotation.apitips.ApiOperation;
import com.acme.common.core.base.R;
import com.acme.common.security.annotation.RequiresPermissions;
import com.acme.demo.domain.FarmVO;
import com.acme.demo.domain.FarmQuery;
import java.util.List;
import java.util.Map;

/**
 * 农田Controller
 *
 * @module 土地资源管理
 * @folder 土地资源管理/农田
 */
@RestController
@RequestMapping("/farm")
public class FarmController {

    /**
     * 查询农田列表
     *
     * @response List<FarmVO>
     */
    @ApiOperation("查询农田列表")
    @RequiresPermissions(value = {"farm:list", "farm:query"}, logical = Logical.OR)
    @GetMapping({"/list", "/page"})
    public R<?> list(FarmQuery query, @ApiParam(hidden = true) String secret) {
        return null;
    }

    /**
     * 修改
     */
    @ApiOperation("根据列修改")
    @PostMapping("/updateByColumn")
    public R<?> updateByColumn(@RequestBody Map<String, Object> model) {
        return null;
    }

    /**
     * 公开接口
     * @status released
     */
    @Public
    @RequestMapping("/open")
    public R<String> open() {
        return null;
    }

    /**
     * 内部
     * @hide
     */
    @GetMapping("/internal")
    public R<String> internal() {
        return null;
    }
}
"#;

const VO: &str = r#"
package com.acme.demo.domain;

import java.util.Date;

public class FarmVO {
    /** 名称 */
    private String name;

    /**
     * 类型
     * @see FarmType
     */
    private Integer type;

    /** 状态 */
    private FarmStatus status;

    /**
     * 面积
     * @mock @float(0,100)
     */
    private Double area;

    /** 创建时间 */
    private Date createTime;

    /** 日志 */
    private String log;
}
"#;

const QUERY: &str = r#"
package com.acme.demo.domain;

public class FarmQuery {
    /** 关键字 */
    private String keyword;
}
"#;

const FARM_TYPE: &str = r#"
package com.acme.demo.domain;

import com.acme.common.core.base.BaseEnum;

@Getter
@AllArgsConstructor
public enum FarmType implements BaseEnum {
    /** 水田 */
    PADDY(1, "水田"),
    DRY(2, "旱地");

    private final Integer code;
    private final String info;
}
"#;

const FARM_STATUS: &str = r#"
package com.acme.demo.domain;

public enum FarmStatus {
    ON("1", "启用"),
    OFF("0", "停用");

    private String value;
    private String label;

    FarmStatus(String value, String label) {
        this.value = value;
        this.label = label;
    }
}
"#;

const RULES: &str = r#"
module=#module
folder.name=#folder
ignore=#hide
# 枚举
api.tags=@com.acme.common.security.annotation.RequiresPermissions
api.name=@com.acme.common.core.annotation.apitips.ApiOperation
api.status=#status
path.multi=all
param.ignore=@io.swagger.annotations.ApiParam#hidden
param.ignore=groovy:it.type().name().startsWith("java.util.Map")
method.return=#response
method.default.http.method=POST
method.additional.header[!@com.acme.demo.Public]={name: "Authorization",value: "",description: "认证 Token",required:true}
class.prefix.path=/eco
enum.use.custom[com.acme.demo.domain.FarmType]=code
json.rule.enum.convert[com.acme.demo.domain.FarmStatus]=~#value
json.rule.convert[java.util.Date]=java.lang.Long
field.mock=#mock
field.ignore=log
"#;

fn files() -> Vec<(String, String)> {
    vec![
        ("demo/src/main/java/com/acme/demo/controller/FarmController.java".into(), CONTROLLER.into()),
        ("demo/src/main/java/com/acme/demo/domain/FarmVO.java".into(), VO.into()),
        ("demo/src/main/java/com/acme/demo/domain/FarmQuery.java".into(), QUERY.into()),
        ("demo/src/main/java/com/acme/demo/domain/FarmType.java".into(), FARM_TYPE.into()),
        ("demo/src/main/java/com/acme/demo/domain/FarmStatus.java".into(), FARM_STATUS.into()),
    ]
}

fn scan(rules: &str) -> apifox_core::model::ApiDoc {
    let files = files();
    let book = RuleBook::load(&[("demo/.apifox-helper.properties".into(), rules.into())], |_| None);
    let paths: Vec<String> = files.iter().map(|(p, _)| p.clone()).collect();
    scan_modules_scoped_rules(
        &paths,
        |rel| files.iter().find(|(p, _)| p == rel).map(|(_, t)| t.clone()),
        &["demo".to_string()],
        &[],
        &book,
    )
    .docs
    .remove(0)
}

#[test]
fn class_and_method_rules() {
    let doc = scan(RULES);
    let paths: Vec<String> = doc.endpoints.iter().map(|e| format!("{} {}", e.method, e.path)).collect();
    // path.multi=all, class.prefix.path, method.default.http.method, ignore=#hide
    assert_eq!(
        paths,
        vec![
            "GET /eco/farm/list",
            "POST /eco/farm/open",
            "GET /eco/farm/page",
            "POST /eco/farm/updateByColumn",
        ]
    );
    let list = &doc.endpoints[0];
    assert!(list.prefixed);
    assert_eq!(list.module, "土地资源管理");
    assert_eq!(list.folder.as_deref(), Some("土地资源管理/农田"));
    assert_eq!(list.summary, "查询农田列表");
    assert_eq!(list.tags.as_deref(), Some(&["farm:list".to_string(), "farm:query".to_string()][..]));
    // method.return=#response, R<?> unwrapped
    assert_eq!(
        list.responses[0].ty,
        Some(Ty::Array(Box::new(Ty::Ref("FarmVO".into()))))
    );
    // @ApiParam(hidden = true) ignored by param.ignore; header added.
    let names: Vec<(&str, ParamIn)> = list.params.iter().map(|p| (p.name.as_str(), p.location)).collect();
    assert_eq!(names, vec![("query", ParamIn::Query), ("Authorization", ParamIn::Header)]);

    let open = &doc.endpoints[1];
    assert_eq!(open.status.as_deref(), Some("released"));
    assert!(open.params.iter().all(|p| p.name != "Authorization"));
    // A class-level @folder applies to every method.
    assert_eq!(open.folder.as_deref(), Some("土地资源管理/农田"));
}

#[test]
fn field_and_enum_rules() {
    let doc = scan(RULES);
    let json: Value = serde_json::from_str(&openapi::render(&doc)).unwrap();
    let props = &json["components"]["schemas"]["FarmVO"]["properties"];
    // @see FarmType + enum.use.custom=code
    assert_eq!(props["type"]["type"], "integer");
    assert_eq!(props["type"]["enum"], serde_json::json!([1, 2]));
    assert_eq!(props["type"]["x-apifox-enum"][0]["description"], "水田");
    assert_eq!(props["type"]["x-apifox-enum"][1]["description"], "旱地");
    // json.rule.enum.convert=~#value (explicit constructor)
    let status = &json["components"]["schemas"]["FarmStatus"];
    assert_eq!(status["type"], "string");
    assert_eq!(status["enum"], serde_json::json!(["1", "0"]));
    assert_eq!(status["x-apifox-enum"][0]["description"], "启用");
    // field.mock=#mock, json.rule.convert Date -> Long, field.ignore=log
    assert_eq!(props["area"]["x-apifox-mock"], "@float(0,100)");
    assert_eq!(props["createTime"]["format"], "int64");
    assert!(props.get("log").is_none());
    let op = &json["paths"]["/eco/farm/list"]["get"];
    assert_eq!(op["x-apifox-folder"], "土地资源管理/农田");
    assert_eq!(op["tags"], serde_json::json!(["farm:list", "farm:query"]));
    assert_eq!(json["paths"]["/eco/farm/open"]["post"]["x-apifox-status"], "released");
}

#[test]
fn without_rules_the_export_is_unchanged() {
    let files = files();
    let paths: Vec<String> = files.iter().map(|(p, _)| p.clone()).collect();
    let plain = scan_modules_scoped_rules(
        &paths,
        |rel| files.iter().find(|(p, _)| p == rel).map(|(_, t)| t.clone()),
        &["demo".to_string()],
        &[],
        &RuleBook::default(),
    )
    .docs
    .remove(0);
    let ep = plain.endpoints.iter().find(|e| e.path == "/farm/list").expect("no prefix");
    assert!(ep.folder.is_none() && ep.tags.is_none() && ep.module.is_empty());
    assert!(plain.endpoints.iter().any(|e| e.path == "/farm/internal"));
    let json: Value = serde_json::from_str(&openapi::render(&plain)).unwrap();
    assert!(json["paths"]["/farm/list"]["get"].get("x-apifox-folder").is_none());
    // `@response` is only read through `method.return=#response`.
    assert!(json["components"]["schemas"].get("FarmVO").is_none());
}

#[test]
fn default_folder_is_the_controller_title() {
    let doc = scan("api.name=@com.acme.common.core.annotation.apitips.ApiOperation\n");
    let ep = doc.endpoints.iter().find(|e| e.path == "/farm/list").unwrap();
    assert_eq!(ep.folder.as_deref(), Some("农田Controller"));
    assert_eq!(ep.tags.as_deref(), Some(&[][..]));
}
