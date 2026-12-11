//! 进阶数据：LibreHardwareService 共享内存里的**全部原始传感器**。
//!
//! 与普通指标的分工：
//! - 普通指标（含外设电量）已由 `metrics` / `peripherals` 处理，不在本模块；
//! - 这里只处理“又杂又不好分类”的原始传感器，按素材声明的范围过滤后提供。
//!
//! 三种出口共用同一份数据/规则：
//! - `GET /advanced` 全量 JSON（排查/导出）
//! - `POST /advanced` 按 `AdvancedRequest` 过滤后的 JSON（面板申请推送）
//! - `advanced_export` 静态 TOML/TXT（设置页「导出全部快照」）

use serde::{Deserialize, Serialize};

use crate::logging;
use crate::source_lhws;

#[derive(Serialize)]
struct Meta {
    app: &'static str,
    version: &'static str,
    exported_at: String,
    source: &'static str,
    note: &'static str,
    sensor_count: usize,
    hardware_count: usize,
}

#[derive(Serialize)]
struct Help {
    summary: &'static str,
    fields: Vec<&'static str>,
    ai_usage: &'static str,
    privacy: &'static str,
}

#[derive(Serialize, Clone)]
pub struct SensorRow {
    hardware_type: String,
    hardware_name: String,
    sensor_type: String,
    name: String,
    identifier: String,
    value: f64,
}

/// 素材在 `<script id="advanced-request">` 里声明的范围。
///
/// 只覆盖原始传感器；普通指标与外设电量不走这里。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AdvancedRequest {
    pub enabled: bool,
    /// true = 全部原始传感器，忽略下面三个条件。
    pub all: bool,
    pub hardware_types: Vec<String>,
    pub sensor_types: Vec<String>,
    /// 精确标识；非空时优先于类型条件。
    pub identifiers: Vec<String>,
}

impl AdvancedRequest {
    /// 是否真的“使用进阶数据”：三角标与后端过滤共用这一个判断。
    pub fn active(&self) -> bool {
        self.enabled
            && (self.all
                || !self.hardware_types.is_empty()
                || !self.sensor_types.is_empty()
                || !self.identifiers.is_empty())
    }

    fn matches(&self, s: &SensorRow) -> bool {
        if !self.enabled {
            return false;
        }
        // 精确标识优先：写了 ID 就只认 ID，不再看类型。
        if !self.identifiers.is_empty() {
            return self.identifiers.iter().any(|x| x == &s.identifier);
        }
        if self.all {
            return true;
        }
        self.hardware_types
            .iter()
            .any(|x| x.eq_ignore_ascii_case(&s.hardware_type))
            || self
                .sensor_types
                .iter()
                .any(|x| x.eq_ignore_ascii_case(&s.sensor_type))
    }
}

#[derive(Serialize)]
struct Export {
    meta: Meta,
    help: Help,
    sensors: Vec<SensorRow>,
}

fn help_text() -> Help {
    Help {
        summary: "本文件是佳点监控在导出瞬间抓取的静态快照：LibreHardwareService 共享内存里的全部原始传感器。值不会自动更新，重新导出才会刷新。",
        fields: vec![
            "meta.exported_at：导出时刻（本机时间）；本文件所有数值都属于这一刻。",
            "sensors[]：全部有效数值传感器。hardware_type/hardware_name 是硬件归属，sensor_type 是 LHS 传感器大类（Temperature/Voltage/Power/Fan/Load/...），identifier 是 LHS 唯一标识（同一硬件内稳定）。",
            "sensors[].value：LHS 原始数值，未做单位换算；单位请结合 identifier 或 LHS 传感器名判断。",
            "普通指标、标准槽位、外设电量不在这里：它们由上位机的 /metrics 与 /peripherals 提供。",
        ],
        ai_usage: "需要为素材新增/修正指标映射时，把本文件整段提供给 AI：先看 sensors[] 里有没有目标传感器与 identifier，再让 AI 决定映射；不要凭空猜名字。",
        privacy: "文件包含本机硬件型号与传感器名，不含序列号、MAC、用户名或盘符路径；对外分享前仍建议自行检查。",
    }
}

fn q(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn num(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "0".into()
    }
}

fn sensor_rows() -> Vec<SensorRow> {
    let text = source_lhws::dump_raw_json();
    let arr: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap_or_default();
    arr.into_iter()
        .filter_map(|v| {
            Some(SensorRow {
                hardware_type: v.get("hardwareType")?.as_str()?.to_string(),
                hardware_name: v.get("hardwareName")?.as_str()?.to_string(),
                sensor_type: v.get("sensorType")?.as_str()?.to_string(),
                name: v.get("name")?.as_str()?.to_string(),
                identifier: v.get("identifier")?.as_str()?.to_string(),
                value: v.get("value")?.as_f64()?,
            })
        })
        .collect()
}

fn build_export(req: Option<&AdvancedRequest>) -> Result<Export, String> {
    let all = sensor_rows();
    let sensors: Vec<SensorRow> = match req {
        Some(r) => all.into_iter().filter(|s| r.matches(s)).collect(),
        None => all,
    };
    let hardware_count = sensors
        .iter()
        .map(|s| (&s.hardware_type, &s.hardware_name))
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    Ok(Export {
        meta: Meta {
            app: "jiadian-monitor",
            version: env!("CARGO_PKG_VERSION"),
            exported_at: logging::timestamp(),
            source: "LibreHardwareService（LHS）共享内存",
            note: "静态快照；值为导出瞬间读数，不会自动更新。",
            sensor_count: sensors.len(),
            hardware_count,
        },
        help: help_text(),
        sensors,
    })
}

fn body_text(e: &Export) -> String {
    let meta = &e.meta;
    let help = &e.help;
    let mut body = String::new();
    body.push_str("[meta]\n");
    body.push_str(&format!("app = {}\n", q(meta.app)));
    body.push_str(&format!("version = {}\n", q(meta.version)));
    body.push_str(&format!("exported_at = {}\n", q(&meta.exported_at)));
    body.push_str(&format!("source = {}\n", q(meta.source)));
    body.push_str(&format!("note = {}\n", q(meta.note)));
    body.push_str(&format!("sensor_count = {}\n", meta.sensor_count));
    body.push_str(&format!("hardware_count = {}\n\n", meta.hardware_count));

    body.push_str("[help]\n");
    body.push_str(&format!("summary = {}\n", q(help.summary)));
    body.push_str("fields = [\n");
    for f in &help.fields {
        body.push_str(&format!("  {},\n", q(f)));
    }
    body.push_str("]\n");
    body.push_str(&format!("ai_usage = {}\n", q(help.ai_usage)));
    body.push_str(&format!("privacy = {}\n", q(help.privacy)));

    for s in &e.sensors {
        body.push_str("\n[[sensors]]\n");
        body.push_str(&format!("hardware_type = {}\n", q(&s.hardware_type)));
        body.push_str(&format!("hardware_name = {}\n", q(&s.hardware_name)));
        body.push_str(&format!("sensor_type = {}\n", q(&s.sensor_type)));
        body.push_str(&format!("name = {}\n", q(&s.name)));
        body.push_str(&format!("identifier = {}\n", q(&s.identifier)));
        body.push_str(&format!("value = {}\n", num(s.value)));
    }
    body
}

fn with_header(e: &Export) -> String {
    let body = body_text(e);
    format!(
        "# ============================================================\n\
         # 佳点监控 · 进阶数据（原始传感器全量快照）\n\
         # 导出时间：{}\n\
         # 数据来源：LibreHardwareService 共享内存\n\
         # 说明：本文件是静态快照，不是实时流；字段含义见 [help]。\n\
         # ============================================================\n\n{body}",
        e.meta.exported_at
    )
}

/// 全量 TOML（设置页导出）。
pub fn build_text() -> Result<String, String> {
    build_export(None).map(|e| with_header(&e))
}

/// 全量 JSON（`GET /advanced`）。
pub fn snapshot_json() -> Result<String, String> {
    let e = build_export(None)?;
    serde_json::to_string_pretty(&e).map_err(|e| format!("生成 JSON 失败：{e}"))
}

/// 按素材声明过滤后的 JSON（`POST /advanced`）。
pub fn filtered_json(req: &AdvancedRequest) -> Result<String, String> {
    let e = build_export(Some(req))?;
    serde_json::to_string_pretty(&e).map_err(|e| format!("生成 JSON 失败：{e}"))
}

/// 当前机器可选的过滤面（给页面 / AI 填 advanced-request 用）。
pub fn schema_json() -> String {
    let rows = sensor_rows();
    let uniq = |v: &mut Vec<String>| {
        v.sort();
        v.dedup();
    };
    let mut hardware_types: Vec<String> = rows.iter().map(|s| s.hardware_type.clone()).collect();
    let mut sensor_types: Vec<String> = rows.iter().map(|s| s.sensor_type.clone()).collect();
    let mut identifiers: Vec<String> = rows.iter().map(|s| s.identifier.clone()).collect();
    uniq(&mut hardware_types);
    uniq(&mut sensor_types);
    uniq(&mut identifiers);
    serde_json::json!({
        "sensor_count": rows.len(),
        "hardware_types": hardware_types,
        "sensor_types": sensor_types,
        "identifiers": identifiers,
    })
    .to_string()
}

/// 写文件。路径由前端保存对话框给出；扩展名不影响内容。
pub fn export_to(path: &str) -> Result<(String, usize), String> {
    let text = build_text()?;
    std::fs::write(path, text.as_bytes()).map_err(|e| format!("写入失败：{e}"))?;
    Ok((path.to_string(), text.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_is_valid_toml() {
        let text = build_text().expect("build export");
        let value: toml::Value = toml::from_str(&text).expect("export must be valid TOML");
        let sensors = value
            .get("sensors")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        assert_eq!(
            value
                .get("meta")
                .and_then(|m| m.get("sensor_count"))
                .and_then(|v| v.as_integer()),
            Some(sensors as i64)
        );
    }

    #[test]
    fn request_priority_is_identifier_first() {
        let s = SensorRow {
            hardware_type: "Motherboard".into(),
            hardware_name: "Board".into(),
            sensor_type: "Voltage".into(),
            name: "3.3V".into(),
            identifier: "/lpc/x/0/voltage/1".into(),
            value: 3.3,
        };
        let mut r = AdvancedRequest {
            enabled: true,
            all: true,
            ..Default::default()
        };
        r.identifiers.push("/other".into());
        assert!(!r.matches(&s), "identifiers 非空时应忽略 all/类型条件");
    }
}
