# FPS 独立可选扩展（1.1.3）

FPS 有独立开关、字段字典、申请入口、页面回调和一次性快照。`/metrics`、`/advanced`、`/advanced/schema` 和原始传感器导出保持原样。`advanced-request` 的 `all` 仅覆盖原始传感器。面板高刷控制小屏刷新上限，与被测应用的帧率无关。

## 使用条件

在「性能与数据源 → FPS」打开按需采集，再点「下载并校验」。Windows x64 使用 [PresentMon 2.6.1 官方独立程序](https://github.com/GameTechDev/PresentMon/releases/tag/v2.6.1)，不安装服务。采集器和许可保存在 `%LOCALAPPDATA%/jiadian-monitor/presentmon/2.6.1/`。启动前验证文件长度 980320 字节及 SHA-256 `809c339627136cb618b1c702a330045614d90bed42a9a4c74f0d817d8142845a`。

- `settings.ini` 的 `[app]` 下，`fps_enabled=0` 和 `fps_admin=0` 均为默认值。只查看字段或窗口几何状态时无须开启或下载。
- 普通权限下按需启动一个采集器。缺少 ETW 权限时，可由管理员将用户加入 Performance Log Users，注销后重新登录。受保护的进程或以其他身份运行的程序可能没有完整数据。
- 管理员模式只对已校验的 PresentMon 请求 UAC，主程序不提升。主程序未提权时，经一次授权启动本程序的 `--fps-admin-helper` 辅助进程，持续以管理员身份运行 PresentMon 并逐行写出结果，停止采集或主程序退出时一并结束并清理临时文件；若主程序本身已以管理员身份运行，则直接继承令牌采集，不再二次请求。取消授权或启动失败不自动反复弹窗。出错后查看设置页「重新检测」，排除原因后关闭再开启采集。
- 采集器接收多个进程的帧记录。实时目标窗口按「程序检测」名单优先：多个名单窗口同时存在时以**先识别到的（名单顺序）**为准；任一名单窗口处于全屏时以全屏窗口为准；名单未启用或没有对应窗口时回落到前台窗口。窗口化程序同样可取帧率，多进程程序（浏览器 / Electron / WebView2 等）会把窗口进程及其 GPU/渲染子进程提交的帧合并到该窗口。
- **两个全屏判断不要混用**：目标选择用的「全屏优先」只是内部优先级辅助信号，不对外输出；`/activity` 的 `isFullscreen`（及 `/fps/window` 的窗口状态）才是对外状态。两者共用几何判定代码，`fullscreen_unknown` 表示仅几何判定且缺少 PresentMode 证据。完整快照可能包含进程文件名、PID 和交换链地址，分享前请检查。未读取窗口标题。

## 独立 API

基址为 `http://127.0.0.1:8766`，也支持已绑定的 IPv6 回环地址。根目录 `GET /` 的 `fps` 数组单列本组接口。POST 请求使用 `application/json`。除字典外，接受无 Origin 的本机客户端、Origin 为 null 的本地素材，以及当前运行的在线面板所属来源。在线页面自行请求接口。

| 方法和路径 | 用法 |
|---|---|
| `POST /fps` | 发送 `{"fields":["displayedFps","isFullscreen"]}`，示例返回 `{"displayedFps":59.8,"isFullscreen":true}`。只有点名字段，没有传感器数组。 |
| `GET /fps/schema` | 返回以字段名为键的字典。每项含 `type`、`unit`、`description`、`condition`。 |
| `GET /fps/snapshot` | 获取全字段 JSON。设置中的「导出 FPS JSON」使用同一生成逻辑。 |
| `GET /fps/window` | 读取当前**目标窗口**（名单优先，规则见上）的 `state` 和序号 `seq`。 |
| `POST /fps/window` | 发送 `{"since":12}` 获取序号大于 12 的 `events`。保存响应的 `seq` 供下一轮使用。 |

字段名区分大小写。`fields` 为 1 到 128 个已知名称，空数组、未知字段、`all` 和额外的传感器选择条件返回 HTTP 400。未授权来源返回 403。`panel` 为本地注入脚本附带的会话编号，普通调用者省略。已暂停或过期的会话返回 `{"paused":true}`。

### 实时取值与快照

首次请求可能尚无数据。实时接口用 `null` 表示未采到或不可用，数值 `0` 仍按零显示。建议等上一轮结束后再发下一轮。最后一次申请 PresentMon 字段后保留 4 秒短租约，便于多个页面共用采集器。普通权限下，所有租约和快照读取结束后退出。窗口字段本身不启动 PresentMon。

快照最多等待约 5 秒取得有效提交帧率。HTTP 同时只处理一份快照，繁忙时返回 429。快照不续实时租约。响应顶层包含 `source`、`exportedAt`、`status`、`message` 和 `fields`。每项在字典基础上增加 `value`，值为 `null` 时另有 `reason`。关闭采集仍能用 HTTP 获取完整字段说明。校验时比较 `Object.keys(snapshot.fields).sort()` 和 `Object.keys(schema).sort()`，两者应完全相同。

## 本地素材

```html
<span id="rate">—</span>
<script type="application/json" id="fps-request">
{"fields":["displayedFps"]}
</script>
<script>
window.__setFps = function (d) {
  document.getElementById('rate').textContent = d.displayedFps == null
    ? '—' : Math.round(d.displayedFps) + ' FPS';
};
</script>
```

声明和回调都存在时才申请。可设置 `"enabled":false` 暂停。注入脚本按每秒一次调度，扣除请求耗时。数值不变也回调，最近一次结果保存在 `window.__fps`。请求超时或 WebView 定时器被节流时可能延迟，慢请求不并发补发。不需要 `__setSlot` 或 `__setAdvanced`。

## 页面组和窗口变化

```js
function connect() {
  const view = window.jiadianGroups.subscribe('game-layout', {
    fps: ['displayedFps'],
    onData(d) {
      document.getElementById('rate').textContent = d.displayedFps?.toFixed(0) ?? '—';
    },
    onWindow(s) {
      if (s.isFullscreen == null) return;
      document.body.dataset.layout = s.isFullscreen ? 'game' : 'desktop';
      document.body.dataset.mode = s.windowMode;
    }
  });
  // 应用切换页面组时调用 view.setVisible(false) 或 view.setVisible(true)。
  // 彻底移除组时调用 view.dispose()。
  return view;
}
if (window.jiadianGroups) connect();
else window.addEventListener('jiadian-groups-ready', connect, { once: true });
```

只关心状态时省略 `fps` 和 `onData`。相同组名再次订阅会替换旧组。每组独立维护字段和事件游标。本地注入脚本先按字段字典过滤拼写错误，整页声明和所有可见组每轮只发一个 `POST /fps`。整页回调和各组回调都只收到各自申请的字段。窗口变化通道按每秒一次独立轮询，与数值请求错开启动，按顺序回放期间记录的变化。第一次、恢复可见或游标过期时，`initial` 为 true。离屏 WebView 正常工作时也可能处于隐藏状态，因此组的可见性由素材显式控制。

窗口状态包含目标窗口的 `pid`、`isFullscreen`、`windowMode`、`confidence`。后端约每 150 毫秒检查一次，最近 64 次不同状态可回放。
这里的窗口状态描述的是 **FPS 目标窗口**（按程序名单优先、多个名单窗口时全屏优先或先识别到者优先）；它不改变 `/activity` 对外输出的真实全屏状态。两者底层几何规则一致，但用途不同。`reset=true` 时使用最新 `state` 重新同步，否则按顺序处理 `events[].state` 和 `events[].seq`。短于采样间隔的变化可能漏掉。

| windowMode | isFullscreen | 判据与局限 |
|---|---|---|
| `windowed` | false | 客户区没有覆盖整个显示器。 |
| `fullscreen_unknown` | true | 无边框客户区逐边匹配屏幕，但缺少有效的同 PID 呈现模式。 |
| `borderless` | true | 全屏几何结合 Independent Flip 或合成路径推断，置信度中等。 |
| `exclusive` | true | 全屏几何结合 Hardware Legacy Flip 或 Legacy Copy 路径推断，置信度中等。 |
| `unknown` | null | 无有效前台窗口、正在切换、几何不明确或最大化边框等情况。建议保留当前布局。 |

仅订阅窗口变化时，若希望进一步区分目标窗口的全屏类型，可同时申请 `PresentMode` 并开启采集；窗口化多进程程序的目标窗口本身可能不提交帧，其子进程的 PresentMode 不会自动归属到窗口状态。多交换链、全屏优化或窗口切换可能影响推断。外部推断不能代替程序对自己的交换链查询 `GetFullscreenState`。

## 性能取舍与实测

本机 Windows 11，16 个逻辑处理器，Release 构建。建议每秒一次按字段合并请求。页面可以用 12～16 项，无须分组错秒轮换。每秒更新的是读数，画面可以只改发生变化的文字。

| 每秒取数 | 实值示例响应体 | 取字段与编码中位 | 回环往返中位 | 回环 P95 | 双向 HTTP 字节/轮 |
|---|---:|---:|---:|---:|---:|
| 2 项合并 | 43 B | 0.3 µs | 0.368 ms | 0.768 ms | 443 |
| 3 项合并 | 70 B | 0.4 µs | 0.389 ms | 0.931 ms | 488 |
| 12 项合并 | 253 B | 1.3 µs | 0.373 ms | 0.851 ms | 807 |
| 16 项合并 | 364 B | 1.7 µs | 0.382 ms | 0.897 ms | 963 |
| 16 项分 16 次串行 | — | — | 6.373 ms | 7.064 ms | 6556 |

前两列实值数据使用固定非空样本，每档 10000 次。后三列来自独立回环测试，关闭采集、返回空值，每组预热 1 次后轮换顺序，每秒一轮，共 30 轮。每次新连接，包含请求、响应和 JSON 解析，不包含浏览器预检、渲染、USB、TCP/IP 包头。16 项合并相比拆分，单轮中位耗时缩短约 94%，HTTP 字节减少 85.3%。合并组之间耗时差异小于本次波动，不可据此判定 12 项快于 3 项。

| 影响来源 | 潜在瓶颈 | 优化方向 | 验证指标 |
|---|---|---|---|
| PresentMon 逐帧采集 | CPU 与全机帧事件数量相关。只订阅两项仍需读同一条 CSV 流 | 复用一个进程，按前台 PID 和主交换链过滤。4 秒无需求退租，避免短切页面反复冷启 | 普通权限三轮各 6 秒，CLI 进程 CPU 占全机 0.079%～0.159%，峰值工作集 17.02～17.17 MiB，首行约 1.15～2.24 秒。未计入内核 ETW 和宿主开销 |
| 内存及 I/O | 高帧率下字符串、缓存和临时文件增长 | 正常模式走管道，按链限长，窗口事件最多保留 64 次。管理员辅助进程写临时结果文件，随停止/退出删除 | 普通模式管道约 142 KiB/s，无公网数据推送。另测长时间私有内存增长和管理员临时文件清理 |
| 接口、限流和并发 | 每地址串行接受连接，慢连接或设备查询可能阻塞后续请求。没有全局 QPS 限制 | 整页和可见组每秒合并一次，窗口变化独立错峰。每通道一个在途请求。HTTP 快照并发上限 1，忙时 429，不用于轮询 | 1、4、16 个线程直接读后端时 P95 为 7.4、9.0、57.5 µs，采集关闭，不含 HTTP。监测超时、429、回调间隔及队列长度 |
| 窗口状态、基础指标和电量 | 同时请求可能形成突发，窗口轮询过慢会漏短变化 | 有状态订阅时每 150 ms 检测，页面每秒取一批。基础指标维持原节奏，电量硬件采集仍为 30 秒，读取缓存不等于重新访问设备 | 两次窗口基准 P95 为 1.6 和 21 µs。模拟 80 ms 请求耗时，60 轮触发 60 次数值回调，窗口不变只通知一次 |
| 抓帧、转换和 USB | 高频更新或动画会打断连续 3 帧静止后的 300 ms 退避 | 保留普通 10 fps、高刷约 30 fps 两档。仅变化时更新 DOM，避免每次回调重绘整页 | 两种尺寸离线解码转换 P95 约 0.26～0.36 ms。V1P/V2 按每帧全屏 RGB565 估算，10 fps 为 1.088/1.536 MB/s，30 fps 为 3.264/4.608 MB/s。未计差分、协议和 ACK |

复测命令在 `app/src-tauri` 执行 `cargo test --release --lib profile_fps_ -- --ignored --nocapture --test-threads=1`。截图转换用 `cargo test --release --lib bench_shots -- --ignored --nocapture`。以上为分项测试。实机验收需固定场景，分别对照关闭、2 项、16 项和 16 项加状态通知，记录宿主与 WebView2 CPU、游戏帧时间 P99、内存趋势、实际截图次数、USB ACK 和 60 秒回调数。尚不能据此推断游戏帧率损失。

## 89 项字段清单

实时数值以主交换链近 1 秒内收到的有效间隔聚合，优先选显示样本最多的链，再比较提交样本数和最近活动时刻。最多跟踪 16 条链，每条链保留至多 4096 条样本。每秒最多发布约 10 次缓存。只在有正间隔时计算 `1000 × 有效间隔个数 / 间隔毫秒总和`。原始字段取主链最近一行。

- `presentedFps` 表示提交帧率，含未显示的提交。同一提交对应多次显示时按相同提交时间去重。素材主显示应优先使用本字段。
- `displayedFps` 表示显示变化帧率。生成帧取决于应用、驱动和实际显示路径；窗口化、DWM 合成、刷新率或画面被遮挡时可能停在显示器刷新率（如 60），不代表应用实际提交帧率。
- `pid`、`isFullscreen`、`windowMode`、`confidence` 来自目标窗口判定（名单窗口优先，窗口化多进程会合并子进程提交的帧）。

下面 83 个原始字段是不同输出格式和可选参数的并集。默认采集实测表头有 40 列。旧格式字段、互斥时间格式和依赖应用插桩的列在当前快照中可能为空。逐字段类型、单位、说明和生效条件以 `GET /fps/schema` 为准。

| 字段组 | 列名 |
|---|---|
| 进程和呈现 | `Application`, `ProcessID`, `SwapChainAddress`, `PresentRuntime`, `SyncInterval`, `PresentFlags`, `VidPnSourceId`, `LayerIndex`, `AllowsTearing`, `PresentMode`, `FrameType`, `HybridPresent` |
| 提交和显示时间 | `TimeInMs`, `MsBetweenSimulationStart`, `MsBetweenPresents`, `MsBetweenDisplayChange`, `MsInPresentAPI`, `MsRenderPresentLatency`, `MsUntilDisplayed`, `MsPCLatency`, `DisplayTimeAbs` |
| CPU 和 GPU | `CPUStartTimeInMs`, `MsBetweenAppStart`, `MsCPUBusy`, `MsCPUWait`, `MsGPULatency`, `MsGPUTime`, `MsGPUBusy`, `MsGPUWait`, `MsVideoBusy` |
| 动画和延迟 | `MsAnimationError`, `AnimationTime`, `MsFlipDelay`, `MsAllInputToPhotonLatency`, `MsClickToPhotonLatency`, `MsInstrumentedLatency` |
| 帧标识 | `FrameId`, `PresentId`, `AppFrameId`, `PCLFrameId` |
| 其他时间格式 | `TimeInQPC`, `TimeInDateTime`, `CPUStartTimeInSeconds`, `CPUStartQPC`, `CPUStartQPCTimeInMs`, `CPUStartDateTime`, `CPUStartQPCTime` |
| V2 兼容 | `CPUStartTime`, `FrameTime`, `CPUBusy`, `CPUWait`, `GPULatency`, `GPUTime`, `GPUBusy`, `GPUWait`, `VideoBusy`, `DisplayLatency`, `DisplayedTime`, `AnimationError`, `AllInputToPhotonLatency`, `ClickToPhotonLatency`, `InstrumentedLatency` |
| V1 兼容 | `Runtime`, `Dropped`, `TimeInSeconds`, `msInPresentAPI`, `msBetweenPresents`, `msUntilRenderComplete`, `msUntilDisplayed`, `msBetweenDisplayChange`, `msFlipDelay`, `msUntilRenderStart`, `msGPUActive`, `msGPUVideoActive`, `msSinceInput`, `QPCTime`, `msDisplayTime` |
| 跟踪诊断条件列 | `EtwBufferFillPct`, `EtwBuffersInUse`, `EtwTotalBuffers`, `EtwEventsLost`, `EtwBuffersLost`, `OverflowedPresents` |

参考 [官方 CLI 说明](https://github.com/GameTechDev/PresentMon/blob/v2.6.1/README-ConsoleApplication.md)、[2.6.1 CSV 输出源码](https://github.com/GameTechDev/PresentMon/blob/v2.6.1/PresentMon/CsvOutput.cpp) 和 [Microsoft DXGI 翻转模型说明](https://learn.microsoft.com/windows/win32/direct3ddxgi/for-best-performance--use-dxgi-flip-model)。
