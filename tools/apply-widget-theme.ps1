#requires -Version 7.0
<#
.SYNOPSIS
    为 DeskFX 桌面小部件套用「深色 / 浅色」配色，可选按 8pt 栅格整理分组框。

.DESCRIPTION
    直接改写 %APPDATA%\DeskFX\config.json，写入前自动备份为 config.json.bak-<时间戳>。
    配色通过每个 widget 的 bg_color / header_color / border_color / accent / opacity 生效，
    文字颜色由程序按底色明暗自动切换，无需手工改。

    -Layout 会按「列 × 88 + 16」的系统图标网格重排主屏上的分组框尺寸与位置；
    由于分组框只是原生桌面图标的"外框"，DeskFX 重启时会把各框内的图标重新排布进去，
    所以执行后需要重启 DeskFX 才能看到图标归位。

.PARAMETER Mode
    dark（冷调石墨）或 light（纸白靛蓝）。

.PARAMETER Layout
    同时套用推荐布局（仅作用于 办公 / coding / 调试 / 00-code / 待办事项）。

.PARAMETER ConfigPath
    配置文件路径，默认 %APPDATA%\DeskFX\config.json。

.PARAMETER Force
    DeskFX 正在运行时仍强制写入（不推荐：退出时可能被内存中的配置覆盖）。

.EXAMPLE
    pwsh -File tools\apply-widget-theme.ps1 -Mode dark -Layout
#>
[CmdletBinding()]
param(
    [ValidateSet('dark', 'light')]
    [string]$Mode = 'dark',
    [switch]$Layout,
    [string]$ConfigPath = (Join-Path $env:APPDATA 'DeskFX\config.json'),
    [switch]$Force
)

$ErrorActionPreference = 'Stop'

# ---------------------------------------------------------------- 配色

$palettes = @{
    dark  = @{ opacity = 0.88; bg = 'FF10161E'; header = 'FF1A2330'; border = 'FF2A3546'; accent = 'FF5E9EFF' }
    light = @{ opacity = 0.92; bg = 'FFFFFFFF'; header = 'FFF3F6FA'; border = 'FFD9E2EC'; accent = 'FF2F6FEB' }
}

# 推荐布局：标题 → x, y, w, h（主屏 1920×1080，48px 图标 / 88px 网格）
$layoutMap = [ordered]@{
    '办公'     = @(24, 24, 456, 232)
    'coding'   = @(500, 24, 368, 232)
    '调试'     = @(888, 24, 368, 232)
    '00-code'  = @(1276, 24, 324, 208)
    '待办事项' = @(24, 276, 260, 196)
}

# ---------------------------------------------------------------- 前置检查

if (-not (Test-Path -LiteralPath $ConfigPath)) {
    throw "找不到配置文件：$ConfigPath（先运行一次 DeskFX 生成配置）"
}

if (-not $Force) {
    $running = Get-Process -Name deskfx -ErrorAction SilentlyContinue
    if ($running) {
        throw "DeskFX 正在运行（PID $($running.Id -join ',')）。请在托盘退出 DeskFX 后重试；确定要直接写入可加 -Force。"
    }
}

$pal = $palettes[$Mode]
$cfg = Get-Content -LiteralPath $ConfigPath -Raw | ConvertFrom-Json

$stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$backup = "$ConfigPath.bak-$stamp"
Copy-Item -LiteralPath $ConfigPath -Destination $backup
Write-Host "已备份配置 -> $backup"

# ---------------------------------------------------------------- 应用

$recolored = 0
$moved = 0
# 十六进制转无符号 32 位，避免 PowerShell 把 0xFF... 当成负数写出（Rust 侧 u32 会解析失败）
function ConvertTo-Argb([string]$hex) { [Convert]::ToUInt32($hex, 16) }

$argbBg = ConvertTo-Argb $pal.bg
$argbHeader = ConvertTo-Argb $pal.header
$argbBorder = ConvertTo-Argb $pal.border
$argbAccent = ConvertTo-Argb $pal.accent

foreach ($w in $cfg.widgets) {
    $w.opacity = $pal.opacity
    $w.bg_color = $argbBg
    $w.header_color = $argbHeader
    $w.border_color = $argbBorder
    $w.accent = $argbAccent
    $recolored++

    if ($Layout -and $layoutMap.Contains([string]$w.title)) {
        $rect = $layoutMap[[string]$w.title]
        $w.x = $rect[0]; $w.y = $rect[1]; $w.w = $rect[2]; $w.h = $rect[3]
        $moved++
    }
}

$cfg | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath $ConfigPath -Encoding utf8

Write-Host ("已套用 {0} 配色：{1} 个部件" -f $Mode, $recolored)
if ($Layout) {
    Write-Host ("已重排 {0} 个分组框：{1}" -f $moved, (@($layoutMap.Keys) -join ' / '))
    if ($moved -lt $layoutMap.Count) {
        Write-Host "注意：有分组框标题与预设不一致被跳过，可在设置面板里改名后重跑。"
    }
}
Write-Host "重启 DeskFX 后生效。"
