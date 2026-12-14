# 自动切页演示素材

320×170（V1PRO）单文件素材，用「程序检测」状态自行切页，并用 FPS 独立扩展显示帧率。

## 依赖

1. **程序检测**：设置 → 性能与数据源 → 程序检测，开启后维护名单。
   素材只读取 `activity.json` 里的名单标识，不提交程序名。
2. **FPS（可选）**：设置 → 性能与数据源 → FPS，开启并「下载并校验」PresentMon。
   未安装时游戏页仍会显示，帧率保持 `—`。

演示用的名单（把 `notepad.exe` 换成实际游戏进程名即可）：

```json
{
  "enabled": true,
  "fullscreen": true,
  "lists": [{ "id": "demo", "name": "记事本", "exe": ["notepad.exe"] }]
}
```

## 切页规则

| 状态 | 页面 |
|---|---|
| `isFullscreen === true`，或某名单 `foreground === true` | 游戏页（FPS / 呈现帧率 / 帧时间 / 呈现模式） |
| 名单内程序有窗口打开但不在前台 | 后台页（程序仍在运行） |
| 都未命中，或检测未开启 | 桌面页（CPU / 内存 / GPU / 网络 / 运行时长） |

- 每秒读一次 `GET /activity`；进入游戏页立即切换，离开延迟一轮，过滤 Alt+Tab 抖动。
- `null`（未开启 / 无法判断）不会被当成 `false`（未命中），接口失败时保持原页面。
- `running` 只统计**有窗口打开**的程序；只剩托盘图标不算运行。

## FPS 字段

```html
<script type="application/json" id="fps-request">
{"fields":["displayedFps","presentedFps","MsBetweenPresents","PresentMode"]}
</script>
```

`__setFps` 每秒回调一次；空值显示 `—`，不当 0。

## 校验

```bash
python skills/jiadian-monitor-skills/scripts/check_material.py \
  app/assets/自动切页演示/v1p/index.html --size 320x170
```
