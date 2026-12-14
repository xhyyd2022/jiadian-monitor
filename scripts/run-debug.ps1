# 启动调试版：把 exe 复制到工作区外再运行。
# 工作区内的 WebView2 子进程会被安全策略拦截（0x800700AA），所以不能原地启动。
# 用法：pwsh -File app/scripts/run-debug.ps1 [-Stop] [-WaitSeconds 20]
param(
  [switch]$Stop,
  [int]$WaitSeconds = 20
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$source = Join-Path $root 'src-tauri/target/debug/jiadian-monitor.exe'
$runDir = Join-Path $env:LOCALAPPDATA 'jiadian-dev'
$target = Join-Path $runDir 'jiadian-monitor.exe'

function Get-DevInstances {
  Get-CimInstance Win32_Process -Filter "Name='jiadian-monitor.exe'" |
    Where-Object { $_.ExecutablePath -and $_.ExecutablePath.StartsWith($runDir, 'OrdinalIgnoreCase') }
}

if ($Stop) {
  $running = @(Get-DevInstances)
  if (-not $running) { Write-Host '调试版未在运行。'; exit 0 }
  $running | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
  Write-Host "已停止调试版 $($running.ProcessId -join ', ')。"
  exit 0
}

if (-not (Test-Path -LiteralPath $source)) {
  throw "未找到调试版：$source。先运行 cargo build --features custom-protocol。"
}
New-Item -ItemType Directory -Force -Path $runDir | Out-Null
Copy-Item -LiteralPath $source -Destination $target -Force

# 8766 固定给正式程序。已有实例在听时不再启动，避免两个版本互相抢端口。
$busy = $false
try {
  $null = Invoke-WebRequest -Uri 'http://127.0.0.1:8766/health' -TimeoutSec 2 -UseBasicParsing
  $busy = $true
} catch { }

if ($busy) {
  $owner = Get-CimInstance Win32_Process -Filter "Name='jiadian-monitor.exe'" |
    Select-Object -First 1 -ExpandProperty ExecutablePath
  Write-Host "端口 8766 已被占用（$owner）。请先退出该实例，或在调试版里用 -Stop 后重试。"
  exit 2
}

# 从代理/服务上下文直接 Start-Process 会带隐藏的启动信息，Tauri 的首次 ShowWindow 被忽略，
# 窗口只在任务管理器里可见（标题显示“暂缺”）。交给资源管理器启动才是正常的双击语义。
Start-Process explorer.exe -ArgumentList "`"$target`""
$deadline = (Get-Date).AddSeconds($WaitSeconds)
do {
  Start-Sleep -Milliseconds 500
  try {
    $health = Invoke-RestMethod -Uri 'http://127.0.0.1:8766/health' -TimeoutSec 2
    Write-Host "调试版已启动：$target"
    Write-Host "接口就绪：$($health | ConvertTo-Json -Compress)"
    exit 0
  } catch { }
} while ((Get-Date) -lt $deadline)

Write-Host "已启动，但 ${WaitSeconds}s 内接口未就绪。查看 $runDir\\log\\jiadian.log。"
exit 1
