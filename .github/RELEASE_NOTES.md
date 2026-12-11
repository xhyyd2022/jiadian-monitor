<!--
  发版说明（Release 正文）
  每次发版前改这里；正文会原样放进 GitHub Release（不附加提交列表）。
  **只写本次版本相对上一版的变化**：上一版正文不留在这里，历史看 GitHub Release 页面。
  版本号改这五处：package.json / package-lock.json / src-tauri/tauri.conf.json / src-tauri/Cargo.toml / src-tauri/Cargo.lock（必须一致）。
-->

## v1.0.2 · 进阶原始传感器与在线声明

本次相对 v1.0.1 的更新。

### 进阶数据（LHS 原始传感器）

- 设置 →「性能与数据源」新增 **导出全部快照**：把 LibreHardwareService 共享内存里的全部原始传感器
  写成静态文件，保存时可选 `.toml` 或 `.txt`，内容一致，并带字段说明。
- 素材可选使用进阶数据：在 HTML 里写 `advanced-request` 声明范围，并实现 `__setAdvanced`；
  只有声明和回调都存在才推送，普通指标与外设电量不受影响。
- 进阶范围支持按硬件类型、传感器类型或精确 `identifier` 过滤；`identifier` 优先。
- 使用进阶数据的素材，会在首页主题下拉、素材列表的主题与尺寸后显示 **警告标志**。

### 在线素材

- 在线素材可在 `online/<id>.toml` 手动写 `[advanced]` 声明；列表显示警告标志。
- 在线页面自行按 1 秒 `POST /advanced` 取数，数据仍只留在本机。

### 本机 API

- 新增 `GET /advanced`：全部原始传感器快照。
- 新增 `GET /advanced/schema`：当前机器可用的硬件类型、传感器类型与 `identifier`。
- 新增 `POST /advanced`：按素材声明过滤后返回，避免把几百条杂项全部下发。
