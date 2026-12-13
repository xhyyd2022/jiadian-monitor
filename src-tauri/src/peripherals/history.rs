//! 本机外设历史。只给本轮在场的设备补信息，不从缓存创建设备或选择协议。

use super::Reading;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const VERSION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct Cache {
    version: u32,
    devices: BTreeMap<String, Device>,
}

#[derive(Default, Serialize, Deserialize)]
struct Device {
    // productLike 匹配只能用设备自报的原名，不能用协议推断的型号或用户别名。
    product: Option<String>,
    last: Option<LastReading>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LastReading {
    vid: String,
    pid: String,
    model: String,
    default_name: String,
    battery: u8,
    last_seen_ms: u64,
}

pub(super) struct History {
    path: PathBuf,
    cache: Cache,
    dirty: bool,
}

impl History {
    pub(super) fn load(dir: &Path) -> Self {
        let path = dir.join("cache.toml");
        let cache = fs::read_to_string(&path)
            .ok()
            .and_then(|s| toml::from_str::<Cache>(&s).ok())
            .filter(|c| c.version == VERSION)
            .unwrap_or_else(|| Cache {
                version: VERSION,
                devices: BTreeMap::new(),
            });
        Self {
            path,
            cache,
            dirty: false,
        }
    }

    pub(super) fn product(&self, id: &str) -> Option<&str> {
        self.cache
            .devices
            .get(id)?
            .product
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    pub(super) fn remember_product(&mut self, id: &str, product: &str) {
        let product = product.trim();
        if id.is_empty() || product.is_empty() || self.product(id) == Some(product) {
            return;
        }
        self.cache.devices.entry(id.into()).or_default().product = Some(product.into());
        self.dirty = true;
    }

    pub(super) fn remember(&mut self, id: &str, reading: &Reading) {
        let Some(battery @ 0..=100) = reading.battery else {
            return;
        };
        if id.is_empty()
            || !reading.online
            || reading.stale
            || reading.error.is_some()
            || reading.last_seen_ms == 0
        {
            return;
        }
        let device = self.cache.devices.entry(id.into()).or_default();
        if device
            .last
            .as_ref()
            .is_some_and(|prev| prev.last_seen_ms >= reading.last_seen_ms)
        {
            return;
        }
        let model = reading.model.trim();
        device.last = Some(LastReading {
            vid: reading.vid.clone(),
            pid: reading.pid.clone(),
            model: model.into(),
            default_name: reading.default_name.clone(),
            battery,
            last_seen_ms: reading.last_seen_ms,
        });
        self.dirty = true;
    }

    pub(super) fn restore(&self, id: &str, reading: &mut Reading) {
        let Some(prev) = self.cache.devices.get(id).and_then(|d| d.last.as_ref()) else {
            return;
        };
        if !prev.vid.eq_ignore_ascii_case(&reading.vid)
            || !prev.pid.eq_ignore_ascii_case(&reading.pid)
            || prev.last_seen_ms == 0
            || prev.battery > 100
        {
            return;
        }
        if reading.model.trim().is_empty() && !prev.model.trim().is_empty() {
            reading.model.clone_from(&prev.model);
            reading.default_name = Reading::name_of(&reading.brand, &reading.model);
            if reading.custom_name.is_none() {
                reading.name.clone_from(&reading.default_name);
            }
        }
        if reading.online || reading.battery.is_some() || reading.last_seen_ms > prev.last_seen_ms {
            return;
        }
        reading.battery = Some(prev.battery);
        reading.last_seen_ms = prev.last_seen_ms;
        reading.stale = true;
        reading.online = false;
        reading.charging = None;
    }

    pub(super) fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        // 目录只读或文件被占用时继续用内存，下次有新数据时再尝试。
        self.dirty = false;
        if let Ok(text) = toml::to_string(&self.cache) {
            let _ = replace_file(&self.path, &text);
        }
    }
}

// 临时文件与目标同目录。写完关闭后再替换，失败只清理自己创建的临时文件。
fn replace_file(path: &Path, text: &str) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("toml.{}-{seq}.tmp", std::process::id()));
    let mut file = File::create_new(&tmp)?;
    let result = file.write_all(text.as_bytes());
    drop(file);
    let result = result.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_dir(test: impl FnOnce(&Path)) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("jiadian-history-{}-{seq}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        test(&dir);
        fs::remove_dir_all(&dir).unwrap();
    }

    fn discovered() -> Reading {
        Reading {
            vid: "24AE".into(),
            pid: "1205".into(),
            brand: "雷柏".into(),
            state: "reading".into(),
            protocol: "new".into(),
            ..Reading::default()
        }
    }

    fn live() -> Reading {
        Reading {
            battery: Some(0),
            charging: Some(true),
            last_seen_ms: 500,
            online: true,
            model: "M1".into(),
            default_name: "M1".into(),
            name: "用户起的名字".into(),
            custom_name: Some("用户起的名字".into()),
            protocol: "old".into(),
            state: "live".into(),
            ..discovered()
        }
    }

    #[test]
    fn round_trip_preserves_zero_and_separates_instances() {
        with_dir(|dir| {
            let mut h = History::load(dir);
            h.remember_product("a", "ATK Receiver");
            h.remember_product("b", "Other Receiver");
            h.flush();
            let mut h = History::load(dir);
            h.remember_product("a", "  ");
            h.remember("a", &live());
            h.flush();
            assert!(
                !fs::read_to_string(&h.path)
                    .unwrap()
                    .contains("用户起的名字")
            );
            let h = History::load(dir);
            assert_eq!(h.product("a"), Some("ATK Receiver"));
            assert_eq!(h.product("b"), Some("Other Receiver"));
            let mut row = discovered();
            h.restore("b", &mut row);
            assert!(row.battery.is_none() && row.model.is_empty());
            h.restore("a", &mut row);
            assert_eq!(
                (row.battery, row.charging, row.last_seen_ms),
                (Some(0), None, 500)
            );
            assert!(row.stale && !row.online);
            assert_eq!(row.state, "reading");
            assert_eq!(row.protocol, "new");
            assert_eq!(row.model, "M1");
            assert_eq!(row.default_name, "M1");
            assert_eq!(row.name, "M1");
        });
    }

    #[test]
    fn failed_missing_and_older_results_do_not_replace_last_success() {
        with_dir(|dir| {
            let mut h = History::load(dir);
            h.remember("a", &live());
            let candidate = Reading {
                battery: Some(90),
                last_seen_ms: 600,
                ..live()
            };
            for invalid in [
                Reading {
                    battery: None,
                    ..candidate.clone()
                },
                Reading {
                    battery: Some(101),
                    ..candidate.clone()
                },
                Reading {
                    last_seen_ms: 400,
                    ..candidate.clone()
                },
                Reading {
                    stale: true,
                    ..candidate.clone()
                },
                Reading {
                    error: Some("timeout".into()),
                    ..candidate.clone()
                },
                Reading {
                    online: false,
                    ..candidate
                },
            ] {
                h.remember("a", &invalid);
            }
            let mut row = discovered();
            row.name = "自定义".into();
            row.custom_name = Some(row.name.clone());
            h.restore("a", &mut row);
            assert_eq!(row.name, "自定义");
            assert_eq!(row.default_name, "M1");
            assert_eq!((row.battery, row.last_seen_ms), (Some(0), 500));

            let mut fresh = Reading {
                model: "新型号".into(),
                battery: Some(77),
                ..live()
            };
            h.restore("a", &mut fresh);
            assert_eq!(fresh.model, "新型号");
            assert_eq!((fresh.battery, fresh.charging), (Some(77), Some(true)));
            assert!(fresh.online && !fresh.stale);
        });
    }

    #[test]
    fn broken_cache_and_write_failure_do_not_block_memory_cache() {
        with_dir(|dir| {
            let path = dir.join("cache.toml");
            fs::write(&path, "[invalid").unwrap();
            let mut h = History::load(dir);
            assert!(h.product("a").is_none());
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap(); // 目标无法被文件替换
            h.remember_product("a", "Receiver");
            h.flush();
            assert_eq!(h.product("a"), Some("Receiver"));
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        });
    }
}
