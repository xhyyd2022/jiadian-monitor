//! Isolated WebView2 benchmark. Run via scripts/bench-webview.mjs, never in normal tests.
use super::{diff, render, shot_params, wait_result, webview2_args, RepeatShot};
use serde_json::json;
use std::{
    path::PathBuf,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, FILETIME, HANDLE},
    System::Threading::*,
};

#[repr(C)]
#[derive(Default)]
struct Memory {
    size: u32,
    faults: u32,
    peak: usize,
    working: usize,
    pools: [usize; 4],
    page: usize,
    peak_page: usize,
    private: usize,
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn K32GetProcessMemoryInfo(h: HANDLE, mem: *mut Memory, size: u32) -> i32;
}

fn sample(pids: &[u32]) -> Result<(f64, f64), String> {
    let (mut ticks, mut bytes) = (0u64, 0usize);
    for &pid in pids {
        // SAFETY: synchronous Win32 queries on our own test processes, with initialized out buffers.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid);
            if h.is_null() {
                return Err(format!(
                    "open pid {pid}: {}",
                    std::io::Error::last_os_error()
                ));
            }
            let mut times = [FILETIME::default(); 4];
            let mut m = Memory::default();
            m.size = size_of::<Memory>() as u32;
            let ok = GetProcessTimes(
                h,
                &mut times[0],
                &mut times[1],
                &mut times[2],
                &mut times[3],
            ) != 0
                && K32GetProcessMemoryInfo(h, &mut m, m.size) != 0;
            CloseHandle(h);
            if !ok {
                return Err(format!("query pid {pid}"));
            }
            for t in &times[2..] {
                ticks += (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
            }
            bytes += m.private;
        }
    }
    Ok((ticks as f64 / 1e7, bytes as f64 / 1048576.0))
}

const PAGE: &str = r#"document.body.style='margin:0;background:black';
document.body.innerHTML='<canvas width=320 height=240></canvas>';
const g=document.querySelector('canvas').getContext('2d');
window.draw=(n)=>{g.fillStyle='#102034';g.fillRect(0,0,320,240);
for(let i=0;i<48;i++){g.fillStyle=`hsl(${i*5+140},80%,56%)`;g.fillRect(i*6+16,208,4,-Math.round(85+70*Math.sin(n/9+i/7)));}
g.fillStyle='white';g.font='bold 18px Segoe UI';g.fillText('CPU   '+(n%100)+'%',16,30);};draw(0);true"#;

async fn native(win: &tauri::WebviewWindow) -> Result<Vec<u8>, String> {
    use webview2_com::{
        CapturePreviewCompletedHandler,
        Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
    };
    use windows::Win32::{
        System::Com::{STREAM_SEEK_END, STREAM_SEEK_SET},
        UI::Shell::SHCreateMemStream,
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    // All COM objects stay on the WebView UI thread; send only the owned PNG to the worker.
    win.with_webview(move |web| unsafe {
        let Some(stream) = SHCreateMemStream(None) else {
            return;
        };
        let reader = stream.clone();
        let cb = CapturePreviewCompletedHandler::create(Box::new(move |status| {
            status?;
            let mut len = 0;
            reader.Seek(0, STREAM_SEEK_END, Some(&mut len))?;
            if len == 0 || len > 4 * 1024 * 1024 {
                return Ok(());
            }
            reader.Seek(0, STREAM_SEEK_SET, None)?;
            let mut buf = vec![0u8; len as usize];
            let mut read = 0;
            reader
                .Read(buf.as_mut_ptr().cast(), len as u32, Some(&mut read))
                .ok()?;
            if read as u64 == len {
                let _ = tx.send(buf);
            }
            Ok(())
        }));
        if let Ok(view) = web.controller().CoreWebView2() {
            if let Err(e) =
                view.CapturePreview(COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, &cb)
            {
                eprintln!("CapturePreview: {e}");
            }
        }
    })
    .map_err(|e| e.to_string())?;
    tokio::time::timeout(Duration::from_secs(3), rx)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|_| "native capture failed".into())
}

async fn bench(dir: PathBuf, mode: String, win: tauri::WebviewWindow) -> Result<(), String> {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Controller3;
    use windows::{core::Interface, Win32::Foundation::RECT};
    let (tx, rx) = tokio::sync::oneshot::channel();
    // SAFETY: configure the isolated controller on its owning UI thread before drawing.
    win.with_webview(move |web| unsafe {
        let result = web
            .controller()
            .cast::<ICoreWebView2Controller3>()
            .and_then(|ctrl| {
                ctrl.SetShouldDetectMonitorScaleChanges(false)?;
                ctrl.SetRasterizationScale(1.0)?;
                ctrl.SetBounds(RECT {
                    left: 0,
                    top: 0,
                    right: 320,
                    bottom: 240,
                })
            });
        let _ = tx.send(result);
    })
    .map_err(|e| e.to_string())?;
    rx.await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let port = render::panel_cdp_port()?;
    let active = std::fs::read_to_string(dir.join("EBWebView/DevToolsActivePort"))
        .map_err(|e| e.to_string())?;
    let path = active.lines().nth(1).ok_or("missing browser endpoint")?;
    let mut browser = render::Cdp::connect(&format!("ws://127.0.0.1:{port}{path}")).await?;
    let gpu = browser.call("SystemInfo.getInfo", json!({})).await?["gpu"].take();
    println!(
        "GPU {mode}: {} {} {} {}",
        gpu["devices"][0]["deviceString"],
        gpu["auxAttributes"]["glRenderer"],
        gpu["featureStatus"]["gpu_compositing"],
        gpu["featureStatus"]["rasterization"]
    );
    let mut cdp = render::Cdp::connect(&render::page_ws_url(port)?).await?;
    cdp.call(
        "Emulation.setDeviceMetricsOverride",
        json!({"width":320,"height":240,"deviceScaleFactor":1,"mobile":false}),
    )
    .await?;
    let result = cdp
        .call("Runtime.evaluate", json!({"expression":PAGE}))
        .await?;
    if result["result"]["value"] != true {
        return Err(result.to_string());
    }
    for phase in ["warmup", "draw", "capture", "full", "static", "native"] {
        let procs = browser.call("SystemInfo.getProcessInfo", json!({})).await?;
        let mut pids: Vec<u32> = procs["processInfo"]
            .as_array()
            .ok_or("process list")?
            .iter()
            .filter_map(|p| p["id"].as_u64().map(|n| n as u32))
            .collect();
        if pids.is_empty() {
            return Err("no WebView2 processes".into());
        }
        pids.push(std::process::id());
        pids.sort();
        pids.dedup();
        let mut prev = vec![];
        let mut cache = RepeatShot::default();
        let mut changed = 0;
        let mut shots = Vec::new();
        let mut total = Vec::new();
        let mut hash = 0u64;
        let count = if phase == "warmup" { 45 } else { 120 };
        let before = sample(&pids)?;
        let start = Instant::now();
        for i in 0..count {
            let t = Instant::now();
            let n = if phase == "static" { 0 } else { i };
            let draw = cdp
                .call(
                    "Runtime.evaluate",
                    json!({"expression":format!("draw({n})")}),
                )
                .await?;
            if !draw["exceptionDetails"].is_null() {
                return Err(draw.to_string());
            }
            if phase != "draw" {
                let s = Instant::now();
                let (data, raw) = if phase == "native" {
                    (String::new(), Some(native(&win).await?))
                } else {
                    let id = cdp.cmd("Page.captureScreenshot", shot_params()).await?;
                    (
                        wait_result(&mut cdp, id).await.ok_or("no screenshot")?,
                        None,
                    )
                };
                shots.push(s.elapsed().as_micros());
                if phase != "capture" && (raw.is_some() || !cache.matches(&data, &prev, false)) {
                    let png = match raw {
                        Some(v) => v,
                        None => render::decode_b64(&data)?,
                    };
                    let (rgb, w, h) = render::png_to_rgb565(&png)?;
                    if (w, h) != (320, 240) {
                        return Err(format!("invalid size {w} {h}"));
                    }
                    if prev.is_empty() || !diff::dirty_rects(&prev, &rgb, 320, 240).is_empty() {
                        changed += 1;
                    }
                    cache.remember(data, false);
                    prev = rgb;
                }
            }
            total.push(t.elapsed().as_micros());
            if i == 0 {
                for b in &prev {
                    hash = hash.wrapping_mul(31).wrapping_add(*b as u64);
                }
            }
            tokio::time::sleep_until((start + Duration::from_millis((i + 1) * 33)).into()).await;
        }
        let elapsed = start.elapsed().as_secs_f64();
        let after = sample(&pids)?;
        total.sort();
        shots.sort();
        println!("RESULT {mode} {phase} cpu_core={:.2}% private_mib={:.1} pids={} fps={:.1} shot_us={} total_us={} p95_us={} changed={changed} first={hash:x}",(after.0-before.0)*100./elapsed,after.1,pids.len(),count as f64/elapsed,shots.get(shots.len()/2).unwrap_or(&0),total[total.len()/2],total[total.len()*95/100]);
        if matches!(phase, "full" | "native") && changed < count / 2 {
            return Err("stale animation".into());
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires an isolated WebView2 profile and desktop"]
fn webview_ab() {
    let dir = PathBuf::from(std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").unwrap());
    assert!(dir.join("jiadian-bench.marker").is_file() && !dir.join("EBWebView").exists());
    let mode = std::env::var("JD_BENCH_GPU").unwrap();
    let mut args = webview2_args();
    match mode.as_str() {
        "off" => args.push_str(" --disable-gpu"),
        "auto" => (),
        _ => panic!("bad mode"),
    }
    // Cover setup and shutdown too: the async timeout only starts after window creation.
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        if matches!(done_rx.recv_timeout(Duration::from_secs(95)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
            eprintln!("BENCH timeout during WebView2 startup or teardown");
            std::process::exit(2);
        }
    });
    eprintln!("BENCH creating isolated host");
    let mut ctx = tauri::generate_context!();
    ctx.config_mut().app.windows.clear();
    let (tx, rx) = std::sync::mpsc::channel();
    let app = tauri::Builder::default()
        .any_thread()
        .setup(move |app| {
            // Do not block the event loop during synchronous WebView2 creation.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> Result<(), String> {
            eprintln!("BENCH creating hidden window");
            let win = tauri::WebviewWindowBuilder::new(
                &handle,
                "panel",
                tauri::WebviewUrl::External(tauri::Url::parse("about:blank").map_err(|e| e.to_string())?),
            )
            .inner_size(320., 240.)
            .decorations(false)
            .resizable(false)
            .skip_taskbar(true)
            .visible(false)
            .additional_browser_args(&args)
            .build().map_err(|e| e.to_string())?;
            eprintln!("BENCH hidden window ready");
            win.set_size(tauri::PhysicalSize::new(320u32, 240u32)).map_err(|e| e.to_string())?;
            tokio::runtime::Runtime::new().unwrap().block_on(async {
                        tokio::time::timeout(Duration::from_secs(75), bench(dir, mode, win))
                            .await
                            .map_err(|e| e.to_string())?
                    })
                }))
                .unwrap_or_else(|_| Err("worker panic".into()));
                let _ = tx.send(result);
                handle.exit(0);
            });
            Ok(())
        })
        .build(ctx)
        .unwrap();
    eprintln!("BENCH starting event loop");
    app.run_return(|_, _| {});
    let _ = done_tx.send(());
    rx.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
}
