<!--
  发版说明（Release 正文）
  每次发版前改这里；正文会原样放进 GitHub Release（不附加提交列表）。
  **只写本次版本相对上一个正式发布版本的变化**：上一版正文不留在这里，历史看 GitHub Release 页面。
  若中间有版本号只在本地用过、没有正式发布，下一版正文要把那个版本号期间的变化一并写进来。
  版本号改这五处：package.json / package-lock.json / src-tauri/tauri.conf.json / src-tauri/Cargo.toml / src-tauri/Cargo.lock（必须一致）。
-->

## v1.1.4

本次相对 v1.1.3 重点打磨小白友好的界面文案、校验并修正技能文档与自检脚本、推进事件化与共享状态重构，并启用 `rust-lld` + `thin LTO` 提速构建。

### 界面与文案

- 精简应用内文案、面向小白去术语化（硬件检测组件、系统网络组件、帧率采集与管理员权限提示、外设隐藏/暂不支持/排查步骤、主题配色风格与主题色、设置/素材/在线页说明）。
- 重复操作提示收束，开发者接口与高级协议细节保留在折叠区。

### 架构与性能优化

- `lhws-progress` 安装进度改用 Tauri v2 事件推送（释放锁后 `Emitter::emit`），前端 `useLhwsProgress.ts` 去除 300ms 常驻轮询并保留回退兜底与防竞态清理；`capabilities/default.json` 显式补充 `core:event:default`。
- 新增共享组合式函数 `useThemes.ts`，统一 `App.vue` 与 `MaterialsPage.vue` 的 `list_themes` / `assets_dir` 状态；`onResized` 调试日志限为 `DEV`。
- 新增安全 RAII 模块 `process_util.rs`（`ToolHelpSnapshot` 自动 `CloseHandle`），替换 `activity.rs`、`fps_window.rs`、`handoff.rs` 中 3 处重复的 `CreateToolhelp32Snapshot`。
- `online.rs` 改用 `serde::Serialize` + `toml::to_string_pretty` 替换手写 TOML 序列化。
- `pipeline.rs` 缓存 `FPS_FIELDS_JSON`（`LazyLock`），并将 `pull_js()` 的每秒 `scan()` 改为启动扫描 + `MutationObserver` 按需刷新。
- 构建配置：启用自带 `rust-lld.exe` 链接器（`.cargo/config.toml`）、`[profile.release]` 改为 `lto = "thin"` + `codegen-units = 4`、dev 依赖启用 `opt-level = 2`。

### 技能与自检脚本

- 对照 `v1.1.4` 源码纠偏 `SKILL.md` 与参考文档（`10013` 错误码、`advanced-request` OR 过滤、FPS 权限与 `paused`、`pull_js()`/`fps_groups.js`、`GET /`/`/settings`/`/activity`、`A14` 汇总表、25 套内置主题与 `screenshot.py` 边界）。
- `check_material.py` 修复 `--param` 解析 bug、合并 `--help` 扩展参数说明、消除重复读盘并替换为 `pathlib.Path.read_text`（保持 `sync_base.py --check` 为最新）。
- `add_manifest.py` 改为 `pathlib.Path.read_text` 并复用已读取 HTML。

### 升级提示

- 便携版：用新的 `jiadian-monitor-v1.1.4.zip` 覆盖到原目录即可；`settings.ini`、`activity.json` 与 `assets/` 中已有主题不会被删除，原设置保留。
