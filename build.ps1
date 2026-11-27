#requires -Version 5.1
<#
发布构建脚本：默认的 `cargo build --release` 会把源码绝对路径（C:\Users\<你>\...）作为
panic 位置字符串写进 exe。本脚本用 --remap-path-prefix 把它们重映射掉，并校验产物。

用法：.\build.ps1
#>

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$userDir = $env:USERPROFILE

if ($userDir -match '\s' -or $root -match '\s') {
    throw '路径含空格时 RUSTFLAGS 无法正确解析，请把项目和用户目录放在无空格路径下'
}

# 本机用户目录 → ~，仓库目录 → .（不写死用户名，换机器照常可用）
$env:RUSTFLAGS = "--remap-path-prefix=$userDir=~ --remap-path-prefix=$root=."

function Test-BinaryContains([string]$Path, [string]$Needle) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    return [Text.Encoding]::ASCII.GetString($bytes).Contains($Needle)
}

Push-Location $root
try {
    Write-Host '==> 内置版' -ForegroundColor Cyan
    cargo build --release --offline
    if ($LASTEXITCODE -ne 0) { throw 'cargo build 失败（内置版）' }
    Copy-Item 'target\release\trpg-bot.exe' 'dist\embedded\trpg-bot.exe' -Force

    Write-Host '==> 外置版' -ForegroundColor Cyan
    cargo build --release --offline --no-default-features
    if ($LASTEXITCODE -ne 0) { throw 'cargo build 失败（外置版）' }
    Copy-Item 'target\release\trpg-bot.exe' 'dist\portable\trpg-bot.exe' -Force

    Write-Host '==> 校验产物' -ForegroundColor Cyan
    $bad = 0
    foreach ($exe in @('dist\embedded\trpg-bot.exe', 'dist\portable\trpg-bot.exe')) {
        $leak = @()
        foreach ($needle in @($userDir, $root)) {
            if (Test-BinaryContains $exe $needle) { $leak += $needle }
        }
        if ($leak.Count -gt 0) {
            Write-Host "    [x] $exe 仍含：$($leak -join ', ')" -ForegroundColor Red
            $bad++
        } else {
            Write-Host "    [ok] $exe" -ForegroundColor Green
        }
    }
    if ($bad -gt 0) { throw '产物仍包含本机路径，构建未达预期' }

    Write-Host '==> 打包' -ForegroundColor Cyan
    $zip = Join-Path $root 'dist\trpg-bot-portable.zip'
    Remove-Item $zip -ErrorAction SilentlyContinue
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    [IO.Compression.ZipFile]::CreateFromDirectory(
        (Join-Path $root 'dist\portable'), $zip,
        [IO.Compression.CompressionLevel]::Optimal, $false)
    Write-Host "完成：$zip" -ForegroundColor Green
}
finally {
    Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
    Pop-Location
}
