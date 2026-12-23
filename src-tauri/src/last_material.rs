//! 最近一次成功下发的本地素材记录。
//!
//! 只保留一条（`tag` + `name`），覆盖写入 exe 同级 `last-material.toml`，
//! 不累积历史；与项目其它配置一致采用 TOML。启动时用它恢复退出前的素材。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const MAX_NAME: usize = 120;
const FILE: &str = "last-material.toml";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LastMaterial {
    pub tag: String,
    pub name: String,
}

fn path() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|p| p.join(FILE)))
}

fn valid(r: &LastMaterial) -> bool {
    matches!(r.tag.as_str(), "v1p" | "v2" | "any")
        && !r.name.is_empty()
        && r.name.chars().count() <= MAX_NAME
        && !r.name.chars().any(char::is_control)
        && !r.name.contains(['/', '\\'])
}

fn normalize(mut r: LastMaterial) -> Option<LastMaterial> {
    r.tag = r.tag.trim().to_string();
    r.name = r.name.trim().to_string();
    valid(&r).then_some(r)
}

fn parse(text: &str) -> Option<LastMaterial> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let r: LastMaterial = toml::from_str(text).ok()?;
    normalize(r)
}

fn write(r: &LastMaterial) -> Result<(), String> {
    let p = path().ok_or("无法定位素材记录文件")?;
    let tmp = p.with_extension("toml.tmp");
    let text = toml::to_string(r).map_err(|e| format!("生成素材记录失败：{e}"))?;
    std::fs::write(&tmp, text.as_bytes()).map_err(|e| format!("写入素材记录失败：{e}"))?;
    std::fs::rename(&tmp, &p).map_err(|e| format!("保存素材记录失败：{e}"))?;
    crate::logging::info(&format!("素材记录已更新：{}（{}）", r.name, r.tag));
    Ok(())
}

/// 读取唯一一条记录；缺失、损坏或字段非法时返回 None。
pub fn get() -> Option<LastMaterial> {
    std::fs::read_to_string(path()?).ok().and_then(|s| parse(&s))
}

/// 覆盖写入唯一记录（原子替换）；失败不会留下半截文件。
pub fn set(tag: &str, name: &str) -> Result<(), String> {
    let r = normalize(LastMaterial {
        tag: tag.to_string(),
        name: name.to_string(),
    })
    .ok_or("素材记录无效")?;
    write(&r)
}

/// 清掉无效的记录文件（退出/启动清理用）。
pub fn cleanup() {
    if let Some(p) = path() {
        if p.is_file() && std::fs::read_to_string(&p).ok().and_then(|s| parse(&s)).is_none() {
            let _ = std::fs::remove_file(&p);
        }
    }
}

#[tauri::command]
pub fn last_material_get() -> Option<LastMaterial> {
    get()
}

#[tauri::command]
pub fn last_material_set(tag: String, name: String) -> Result<(), String> {
    set(&tag, &name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_single_record_fields() {
        assert!(valid(&LastMaterial { tag: "v2".into(), name: "霓虹帧率（FPS测试专用）".into() }));
        assert!(!valid(&LastMaterial { tag: "v3".into(), name: "a".into() }));
        assert!(!valid(&LastMaterial { tag: "v2".into(), name: "".into() }));
        assert!(!valid(&LastMaterial { tag: "v2".into(), name: "a/b".into() }));
        assert!(!valid(&LastMaterial { tag: "v2".into(), name: "x".repeat(MAX_NAME + 1) }));
    }

    #[test]
    fn toml_round_trips_and_rejects_bad_input() {
        let r = LastMaterial { tag: "v2".into(), name: "霓虹帧率（FPS测试专用）".into() };
        let text = toml::to_string(&r).unwrap();
        let back = parse(&text).unwrap();
        assert_eq!(back.tag, "v2");
        assert_eq!(back.name, "霓虹帧率（FPS测试专用）");
        for bad in ["", "tag = \"v2\"", "tag = \"v3\"\nname = \"abc\"", "tag = \"v2\"\nname = \"a/b\""] {
            assert!(parse(bad).is_none(), "{bad:?}");
        }
    }
}
