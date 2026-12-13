//! 唯一的调度线程持有在场表和历史记录。发现只做本地匹配，发布后再分发硬件 I/O。
use super::*;
use hid::Endpoint;
use history::History;
use std::sync::{OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Instant;
use tokio::sync::oneshot;

const RESCAN: Duration = Duration::from_secs(10);
const MAX_READERS: usize = 8;

// 界面和 settings.ini 沿用短指纹。内部用完整指纹，避免同型号串读。
fn identity(ep: &Endpoint) -> String {
    format!(
        "{:04x}-{:04x}-{:016x}",
        ep.vid,
        ep.pid,
        instance_hash(&instance_seed(ep))
    )
}

#[derive(Clone)]
struct Plan {
    ep: Endpoint,
    protocol: Arc<Protocol>,
}

struct Device {
    endpoints: Arc<Vec<Endpoint>>,
    reading: Option<Reading>,
    plan: Option<Plan>,
    identify: bool,
    product: Option<String>,
    streak: u32,
    due: Instant,
}

fn base(ep: &Endpoint, brand: &str, key: &str, entry: Option<&model::DeviceEntry>) -> Reading {
    let model = entry
        .and_then(|e| e.model.clone())
        .unwrap_or_else(|| ep.product.clone());
    let name = Reading::name_of(brand, &model);
    Reading {
        vid: format!("{:04X}", ep.vid),
        pid: format!("{:04X}", ep.pid),
        instance: instance_of(ep),
        brand: brand.into(),
        brand_key: key.into(),
        model,
        default_name: name.clone(),
        name,
        category: entry
            .and_then(|e| e.category.clone())
            .unwrap_or_else(|| "Other".into()),
        note: entry.and_then(|e| e.note.clone()),
        ..Reading::default()
    }
}

fn matched(ep: &Endpoint, r: Resolved<'_>) -> (Reading, Plan) {
    let mut row = base(ep, r.brand_name, r.brand_key, r.entry);
    row.protocol = r.protocol_name.into();
    row.transport = r.protocol.transport.label().into();
    row.supported = true;
    row.state = "pending".into();
    row.note = row.note.or_else(|| r.protocol.note.clone());
    if r.entry.is_some_and(|e| !e.accepts(ep.vid, ep.pid)) {
        row.note = Some(format!(
            "PID 命中、VID 未收录，档位是自动试出来的。{}",
            row.note.unwrap_or_default()
        ));
    }
    (
        row,
        Plan {
            ep: ep.clone(),
            protocol: Arc::new(r.protocol.clone()),
        },
    )
}

fn best<'a>(ld: &'a Loaded, eps: &'a [Endpoint]) -> Option<(&'a Endpoint, Resolved<'a>)> {
    eps.iter()
        .filter_map(|ep| resolve(ld, ep).map(|r| (ep, r)))
        .min_by_key(|(_, r)| r.brand_key == "generic")
}

// 仅当 VID/PID 范围和全部报告字段都对得上，才值得补查真实产品名。
fn needs_product(ld: &Loaded, ep: &Endpoint) -> bool {
    ld.index
        .devices
        .iter()
        .filter(|d| {
            d.accepts(ep.vid, ep.pid)
                || (looks_like_peripheral(ep)
                    && matches!(d.pid, model::VidPid::Exact(_))
                    && d.pid.matches(ep.pid))
        })
        .filter_map(|d| ld.brands.get(&d.brand))
        .chain(ld.brands.get("generic"))
        .flat_map(|b| b.protocols.values())
        .filter_map(|p| p.match_spec.as_ref())
        .any(|spec| {
            spec.product_like.is_some() && !match_endpoint(Some(spec), ep) && {
                let mut shape = spec.clone();
                shape.product_like = None;
                match_endpoint(Some(&shape), ep)
            }
        })
}

impl Device {
    fn new(ld: &Loaded, id: &str, eps: Vec<Endpoint>, history: &History) -> Self {
        let mut device = Self {
            endpoints: Arc::new(eps),
            reading: None,
            plan: None,
            identify: false,
            product: history.product(id).map(str::to_owned),
            streak: 0,
            due: Instant::now(),
        };
        let mut candidates = device.endpoints.as_ref().clone();
        if let Some(product) = &device.product {
            for ep in &mut candidates {
                ep.product.clone_from(product);
            }
        }
        let first = &candidates[0];
        let selected = best(ld, &candidates);
        let lookup = device.product.is_none() && candidates.iter().any(|ep| needs_product(ld, ep));
        let loose = selected.is_none()
            && candidates
                .iter()
                .any(|ep| !loose_candidates(ld, ep).is_empty());
        device.identify = lookup || loose;
        let mut row = if let Some((ep, r)) = selected {
            let (row, plan) = matched(ep, r);
            device.plan = Some(plan);
            row
        } else if let Some((key, brand, entry)) = entry_only(ld, first.vid, first.pid) {
            let mut row = base(first, brand, key, Some(entry));
            if !device.identify {
                row.error = Some(format!(
                    "brands/{key}.toml 中没有匹配的协议档位。已知端点：{}",
                    candidates
                        .iter()
                        .map(endpoint_brief)
                        .collect::<Vec<_>>()
                        .join("；")
                ));
                row.state = "unsupported".into();
            }
            row
        } else if device.identify {
            base(first, "HID", "", None)
        } else {
            return device;
        };
        if device.identify {
            row.state = "identifying".into();
        }
        history.restore(id, &mut row);
        device.reading = Some(row);
        device
    }

    fn work(&self, ld: &Arc<Loaded>) -> Option<Work> {
        if self.identify {
            Some(Work::Identify(
                ld.clone(),
                self.endpoints.clone(),
                self.product.clone(),
            ))
        } else {
            self.plan.clone().map(Work::Read)
        }
    }

    fn finish(&mut self, result: Outcome, interval: Duration) {
        let Some(row) = self.reading.as_mut() else {
            return;
        };
        if let Some(product) = result.product {
            self.product = Some(product);
        }
        if let Some((mut resolved, plan)) = result.resolved {
            resolved.battery = row.battery;
            resolved.last_seen_ms = row.last_seen_ms;
            resolved.asleep_since_ms = row.asleep_since_ms;
            *row = resolved;
            self.plan = Some(plan);
            self.identify = false;
        }
        let now = Instant::now();
        let mut delay = interval;
        match result.sample {
            Ok(out) if matches!(out.battery, Some(0..=100)) => {
                row.battery = out.battery;
                row.charging = out.charging;
                row.extras = out.extras;
                if let Some(model) = out.model.filter(|m| !m.trim().is_empty()) {
                    row.model = model;
                    row.default_name = Reading::name_of(&row.brand, &row.model);
                    row.name.clone_from(&row.default_name);
                }
                row.online = true;
                row.stale = false;
                row.state = "live".into();
                row.error = None;
                row.last_seen_ms = now_ms();
                row.asleep_since_ms = None;
                self.streak = 0;
                delay += jitter_for(&key_of(&self.endpoints[0]));
            }
            other => {
                let err = other.err().unwrap_or_else(|| "没有有效电量".into());
                // 不更新 battery 和 last_seen_ms，尤其不能把超时时间当作最后成功时间。
                row.online = false;
                row.charging = None;
                row.extras.clear();
                row.stale = row.battery.is_some();
                if is_occupied(&err) {
                    row.state = "busy".into();
                    delay = delay.max(Duration::from_secs(60));
                } else {
                    self.streak = self.streak.saturating_add(1);
                    row.state = state_of(row.stale, self.streak).into();
                    if row.state == "sleeping" {
                        row.asleep_since_ms.get_or_insert_with(now_ms);
                    }
                    if self.identify || self.streak >= SLEEP_STREAK {
                        delay = delay.max(Duration::from_secs(60));
                    }
                }
                row.error = Some(err);
            }
        }
        self.due = now + delay;
    }
}

enum Work {
    Read(Plan),
    Identify(Arc<Loaded>, Arc<Vec<Endpoint>>, Option<String>),
}
struct Outcome {
    product: Option<String>,
    resolved: Option<(Reading, Plan)>,
    sample: Result<Readout, String>,
}
impl Outcome {
    fn new(sample: Result<Readout, String>) -> Self {
        Self {
            sample,
            product: None,
            resolved: None,
        }
    }
}
fn sample(ep: &Endpoint, protocol: &Protocol) -> Result<Readout, String> {
    hid::HidDevice::open(ep).and_then(|dev| run_protocol(protocol, &dev, ep))
}
impl Work {
    fn run(self) -> Outcome {
        let (ld, eps, mut product) = match self {
            Self::Read(plan) => return Outcome::new(sample(&plan.ep, &plan.protocol)),
            Self::Identify(ld, eps, p) => (ld, eps, p),
        };
        let mut candidates = eps.as_ref().clone();
        if product.is_none() {
            product = candidates
                .iter()
                .find(|ep| needs_product(&ld, ep))
                .map(hid::read_product)
                .filter(|s| !s.trim().is_empty());
        }
        if let Some(name) = &product {
            for ep in &mut candidates {
                ep.product.clone_from(name);
            }
        }
        if let Some((ep, r)) = best(&ld, &candidates) {
            return Outcome {
                product,
                resolved: Some(matched(ep, r)),
                sample: sample(ep, r.protocol),
            };
        }
        // 只有候选的真实回复通过解析才认定协议。直接消费试读结果，不再重复打开。
        for ep in &candidates {
            let mut options = loose_candidates(&ld, ep);
            options.sort_by_key(|c| c.protocol.transport == Transport::Output);
            for r in options {
                if let Ok(out) = sample(ep, r.protocol)
                    && matches!(out.battery, Some(0..=100))
                {
                    return Outcome {
                        product,
                        resolved: Some(matched(ep, r)),
                        sample: Ok(out),
                    };
                }
            }
        }
        Outcome {
            product,
            resolved: None,
            sample: Err("暂未确认可用的电量协议".into()),
        }
    }
}

struct Running {
    generation: Arc<Vec<Endpoint>>,
    handle: JoinHandle<Outcome>,
}
struct Poller {
    ld: Arc<Loaded>,
    history: History,
    devices: BTreeMap<String, Device>,
    running: BTreeMap<String, Running>,
}
impl Poller {
    fn new(ld: Arc<Loaded>) -> Self {
        Self {
            history: History::load(&ld.dir),
            ld,
            devices: BTreeMap::new(),
            running: BTreeMap::new(),
        }
    }
    fn reconcile(&mut self, ld: Arc<Loaded>, endpoints: Vec<Endpoint>, force: bool) {
        if !Arc::ptr_eq(&ld, &self.ld) {
            if self.ld.dir != ld.dir {
                self.history = History::load(&ld.dir);
            }
            self.ld = ld;
            self.devices.clear();
        }
        let mut groups: BTreeMap<String, Vec<Endpoint>> = BTreeMap::new();
        for ep in endpoints {
            if is_target_screen(ep.vid, ep.pid)
                || (ep.input_len == 0 && ep.output_len == 0 && ep.feature_len == 0)
            {
                continue;
            }
            groups.entry(identity(&ep)).or_default().push(ep);
        }
        self.devices.retain(|id, _| groups.contains_key(id));
        for (id, mut eps) in groups {
            eps.sort_by(|a, b| a.path.cmp(&b.path));
            if let Some(old) = self.devices.get_mut(&id)
                && old.endpoints.as_ref() == &eps
            {
                if force {
                    old.due = Instant::now();
                }
                // 离开页面很久或手动刷新时，不能把上次充电状态当成实时值。
                if old.due <= Instant::now()
                    && let Some(r) = &mut old.reading
                    && r.online
                {
                    r.online = false;
                    r.stale = r.battery.is_some();
                    r.charging = None;
                    r.extras.clear();
                    r.state = "pending".into();
                }
                continue;
            }
            let device = Device::new(&self.ld, &id, eps, &self.history);
            self.devices.insert(id, device);
        }
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(self.ld.index.poll.interval_ms.max(30_000))
    }
    fn dispatch(&mut self) {
        let now = Instant::now();
        for (id, device) in &self.devices {
            if self.running.len() >= MAX_READERS {
                break;
            }
            if device.due > now || self.running.contains_key(id) {
                continue;
            }
            let Some(work) = device.work(&self.ld) else {
                continue;
            };
            let handle = thread::Builder::new()
                .name("peripheral-io".into())
                .spawn(move || work.run());
            match handle {
                Ok(handle) => {
                    self.running.insert(
                        id.clone(),
                        Running {
                            generation: device.endpoints.clone(),
                            handle,
                        },
                    );
                }
                Err(e) => {
                    crate::logging::warn(&format!("无法启动外设读取任务：{e}"));
                    break;
                }
            }
        }
    }
    fn collect(&mut self) -> bool {
        let done: Vec<_> = self
            .running
            .iter()
            .filter(|(_, r)| r.handle.is_finished())
            .map(|(id, _)| id.clone())
            .collect();
        let interval = self.interval();
        let mut changed = false;
        for id in done {
            let Some(job) = self.running.remove(&id) else {
                continue;
            };
            let result = job
                .handle
                .join()
                .unwrap_or_else(|_| Outcome::new(Err("读取线程异常退出".into())));
            // 拔出、同路径重插、协议重载都换代。旧任务只回收，不写内存或磁盘。
            let Some(device) = self.devices.get_mut(&id) else {
                continue;
            };
            if !Arc::ptr_eq(&device.endpoints, &job.generation) {
                continue;
            }
            if let Some(product) = &result.product {
                self.history.remember_product(&id, product);
            }
            device.finish(result, interval);
            if let Some(row) = &device.reading {
                self.history.remember(&id, row);
            }
            changed = true;
        }
        changed
    }
    fn snapshot(&self) -> Snapshot {
        let settings = crate::settings::current();
        let mut snap = Snapshot {
            ok: true,
            updated_ms: now_ms(),
            blocked: settings.blocked_peripherals,
            poll_ms: self.interval().as_millis() as u64,
            dir_label: dir_label(&self.ld.dir),
            exe_name: exe_name(),
            errors: self.ld.errors.clone(),
            devices: Vec::new(),
        };
        let mut unknown = BTreeMap::new();
        for device in self.devices.values() {
            let Some(mut row) = device.reading.clone() else {
                if let Some(ep) = device.endpoints.iter().find(|e| looks_like_peripheral(e)) {
                    unknown.insert((ep.vid, ep.pid), ep.product.trim());
                }
                continue;
            };
            apply_names(&mut row, &settings.peripheral_names);
            let name = row.default_name.trim();
            let instance = format!("{name}@{}", row.instance);
            if !snap.blocked.iter().any(|b| b == name || b == &instance) {
                snap.devices.push(row);
            }
        }
        if !unknown.is_empty() {
            let items = unknown
                .iter()
                .take(6)
                .map(|((v, p), name)| format!("{v:04X}:{p:04X} {name}").trim().to_owned())
                .collect::<Vec<_>>();
            let extra = if unknown.len() > 6 {
                format!(" 等 {} 个", unknown.len())
            } else {
                String::new()
            };
            snap.errors.push(format!("未收录的 HID 设备：{}{extra}。在 peripherals/index.toml 的 devices 里补一条 vid/pid 就能开始识别", items.join("、")));
        }
        fn rank(c: &str) -> u8 {
            match c {
                "Keyboard" => 0,
                "Mouse" => 1,
                "Headset" => 2,
                _ => 3,
            }
        }
        snap.devices.sort_by(|a, b| {
            (rank(&a.category), &a.name, &a.instance).cmp(&(
                rank(&b.category),
                &b.name,
                &b.instance,
            ))
        });
        snap
    }
}

fn failure(message: String) -> Snapshot {
    Snapshot {
        updated_ms: now_ms(),
        errors: vec![message],
        ..Snapshot::EMPTY
    }
}

// 诊断命令单独运行一轮，不覆盖 GUI 正在使用的历史文件。
pub(super) fn dump() -> Snapshot {
    let ld = match load_cached() {
        Ok(ld) => ld,
        Err(e) => return failure(e),
    };
    let eps = match hid::list_endpoints() {
        Ok(eps) => eps,
        Err(e) => return failure(e),
    };
    let mut poller = Poller::new(ld.clone());
    poller.reconcile(ld, eps, false);
    let interval = poller.interval();
    for device in poller.devices.values_mut() {
        if let Some(work) = device.work(&poller.ld) {
            device.finish(work.run(), interval);
        }
    }
    poller.snapshot()
}

struct Request {
    force: bool,
    reply: Option<Box<dyn FnOnce(Snapshot) + Send>>,
}
static REQUESTS: OnceLock<mpsc::Sender<Request>> = OnceLock::new();

pub async fn discover(force: bool) -> Result<Snapshot, String> {
    let (tx, rx) = oneshot::channel();
    REQUESTS
        .get()
        .ok_or("外设服务尚未启动")?
        .send(Request {
            force,
            reply: Some(Box::new(move |snap| {
                let _ = tx.send(snap);
            })),
        })
        .map_err(|_| "外设服务已退出")?;
    rx.await.map_err(|_| "外设服务已退出".into())
}

/// 低频访问的面板也能在第一次 GET 时看到列表。仅冷启动或空闲恢复时等待发现，
/// 不等电量，且限制占用本机 API 串行调度的时间。
pub(super) fn api_snapshot() -> Snapshot {
    let last = LAST_CONSUMER_MS.load(std::sync::atomic::Ordering::Relaxed);
    let cached = snapshot();
    if cached.updated_ms != 0 && now_ms().saturating_sub(last) <= 15_000 {
        return cached;
    }
    let (tx, rx) = mpsc::channel();
    if let Some(requests) = REQUESTS.get() {
        let _ = requests.send(Request {
            force: false,
            reply: Some(Box::new(move |snap| {
                let _ = tx.send(snap);
            })),
        });
        return rx
            .recv_timeout(Duration::from_millis(250))
            .unwrap_or(Snapshot::EMPTY);
    }
    Snapshot::EMPTY
}

pub fn refresh() {
    if let Some(tx) = REQUESTS.get() {
        let _ = tx.send(Request {
            force: true,
            reply: None,
        });
    }
}

pub fn spawn() {
    REQUESTS.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        if let Err(e) = thread::Builder::new()
            .name("peripherals".into())
            .spawn(move || run(rx))
        {
            crate::logging::warn(&format!("启动外设服务失败：{e}"));
        }
        tx
    });
}

fn run(rx: mpsc::Receiver<Request>) {
    let mut discovery = hid::Discovery::default();
    let mut poller: Option<Poller> = None;
    let mut scan_at = Instant::now();
    let mut active = false;
    let mut confirmed = false;
    loop {
        let wait = if active || poller.as_ref().is_some_and(|p| !p.running.is_empty()) {
            100
        } else {
            500
        };
        let first = rx.recv_timeout(Duration::from_millis(wait)).ok();
        let requests: Vec<_> = first.into_iter().chain(rx.try_iter()).collect();
        if !requests.is_empty() {
            touch_consumer();
        }
        let was_active = active;
        active = now_ms()
            .saturating_sub(LAST_CONSUMER_MS.load(std::sync::atomic::Ordering::Relaxed))
            <= 15_000;
        if was_active && !active {
            // 空闲时停止扫描。下次 HTTP 请求不能先拿到未经重新确认的旧列表。
            confirmed = false;
            publish(Snapshot::EMPTY);
        }
        let changed = discovery.changed();
        let scan = !requests.is_empty()
            || (active && (!was_active || changed || Instant::now() >= scan_at));
        if scan {
            let force = requests.iter().any(|r| r.force);
            let result = load_cached().and_then(|ld| {
                let eps = discovery
                    .scan()
                    .map_err(|e| format!("枚举 HID 失败：{e}"))?;
                let p = poller.get_or_insert_with(|| Poller::new(ld.clone()));
                p.reconcile(ld, eps, force);
                Ok(p.snapshot())
            });
            confirmed = result.is_ok();
            scan_at = Instant::now()
                + if confirmed {
                    RESCAN
                } else {
                    Duration::from_secs(2)
                };
            let snap = result.unwrap_or_else(failure);
            publish(snap.clone());
            for request in requests {
                if let Some(reply) = request.reply {
                    reply(snap.clone());
                }
            }
        }
        let Some(p) = &mut poller else { continue };
        if p.collect() {
            if confirmed {
                publish(p.snapshot());
            }
            p.history.flush();
        }
        if active && confirmed {
            p.dispatch();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Poller, Endpoint) {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../peripherals");
        let mut ld = load_dir(&dir).unwrap();
        // 测试不读取或写入用户的缓存。
        ld.dir = dir.join("index.toml");
        let ep = Endpoint {
            vid: 0x24ae,
            pid: 0x1205,
            usage_page: 0xff00,
            usage: 2,
            input_len: 7,
            container: "test-a".into(),
            path: "a".into(),
            arrival: 1,
            ..Endpoint::default()
        };
        (Poller::new(Arc::new(ld)), ep)
    }

    fn good(battery: u8) -> Outcome {
        Outcome::new(Ok(Readout {
            battery: Some(battery),
            charging: Some(true),
            ..Default::default()
        }))
    }

    #[test]
    fn restore_only_present_and_keep_success_through_sleep() {
        let (mut p, ep) = fixture();
        let id = identity(&ep);
        let interval = p.interval();
        p.reconcile(p.ld.clone(), vec![ep.clone()], false);
        let device = p.devices.get_mut(&id).unwrap();
        let row = device.reading.as_ref().unwrap();
        assert_eq!(
            (&*row.state, &*row.protocol, row.battery),
            ("pending", "telemetry7", None)
        );
        device.finish(good(71), interval);
        let row = device.reading.as_ref().unwrap();
        let seen = row.last_seen_ms;
        p.history.remember(&id, row);
        p.reconcile(p.ld.clone(), vec![], false);
        assert!(p.devices.is_empty());
        p.reconcile(p.ld.clone(), vec![ep], false);
        let d = p.devices.get_mut(&id).unwrap();
        let r = d.reading.as_ref().unwrap();
        assert_eq!(
            (r.battery, r.last_seen_ms, r.charging),
            (Some(71), seen, None)
        );
        assert!(r.stale && !r.online);
        for _ in 0..SLEEP_STREAK {
            d.finish(Outcome::new(Err("timeout".into())), interval);
        }
        let r = d.reading.as_ref().unwrap();
        assert_eq!(
            (&*r.state, r.battery, r.last_seen_ms),
            ("sleeping", Some(71), seen)
        );
        d.finish(good(0), interval);
        let r = d.reading.as_ref().unwrap();
        assert_eq!((&*r.state, r.battery, r.stale), ("live", Some(0), false));
    }

    #[test]
    fn adding_same_model_preserves_due_and_refresh_marks_history() {
        let (mut p, a) = fixture();
        let id = identity(&a);
        let b = Endpoint {
            container: "test-b".into(),
            path: "b".into(),
            ..a.clone()
        };
        p.reconcile(p.ld.clone(), vec![a.clone()], false);
        let interval = p.interval();
        let d = p.devices.get_mut(&id).unwrap();
        d.finish(good(80), interval);
        let due = d.due;
        let generation = d.endpoints.clone();
        p.reconcile(p.ld.clone(), vec![a.clone(), b.clone()], false);
        assert!(Arc::ptr_eq(&generation, &p.devices[&id].endpoints));
        assert_eq!(p.devices[&id].due, due);
        assert!(p.devices[&id].reading.as_ref().unwrap().online);
        assert_eq!(
            p.devices[&identity(&b)].reading.as_ref().unwrap().battery,
            None
        );
        p.reconcile(p.ld.clone(), vec![a], true);
        let r = p.devices[&id].reading.as_ref().unwrap();
        assert!(r.stale && !r.online && r.charging.is_none());
        assert_eq!(r.battery, Some(80));
    }

    #[test]
    fn fast_device_publishes_before_slow_and_late_result_is_discarded() {
        let (mut p, mut a) = fixture();
        let b = Endpoint {
            container: "test-b".into(),
            path: "b".into(),
            ..a.clone()
        };
        let (tx, rx) = mpsc::channel();
        p.reconcile(p.ld.clone(), vec![a.clone(), b.clone()], false);
        for (id, handle) in [
            (
                identity(&a),
                thread::spawn(move || {
                    rx.recv().unwrap();
                    good(33)
                }),
            ),
            (identity(&b), thread::spawn(|| good(56))),
        ] {
            p.running.insert(
                id.clone(),
                Running {
                    generation: p.devices[&id].endpoints.clone(),
                    handle,
                },
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while !p.collect() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(
            p.devices[&identity(&b)].reading.as_ref().unwrap().battery,
            Some(56)
        );
        assert_eq!(p.running.len(), 1);
        a.arrival += 1;
        p.reconcile(p.ld.clone(), vec![a.clone(), b], false);
        tx.send(()).unwrap();
        while !p.running.is_empty() {
            assert!(!p.collect());
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        p.reconcile(p.ld.clone(), vec![], false);
        p.reconcile(p.ld.clone(), vec![a.clone()], false);
        assert_eq!(
            p.devices[&identity(&a)].reading.as_ref().unwrap().battery,
            None
        );
    }
}
