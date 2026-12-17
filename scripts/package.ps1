# 打包：编译发布版，生成安装包 target\dist\pingfeng-setup-版本号.exe（NSIS）
# 和便携版 target\dist\pingfeng-portable-版本号.zip（exe + 使用说明.txt）。
# 用法（仓库根目录）：
#   .\scripts\package.ps1                 编译并打两个包
#   .\scripts\package.ps1 -SkipBuild      用现有的 target\release\pingfeng.exe 打包
#   .\scripts\package.ps1 -Makensis 路径   指定 makensis.exe（默认找 PATH、环境变量 NSIS_HOME、注册表）
#   .\scripts\package.ps1 -Version 0.1.1   发布新版本：先把 Cargo.toml 的版本号改成它，再编译打包（之后提交、打 v0.1.1 标签）
# 不签名（系统设计「工程结构、依赖、构建发布 · 安装包」）。

param(
    [switch]$SkipBuild,
    [string]$Makensis,
    [string]$Version
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if ($Version) {
    if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw "版本号要写成 X.Y.Z：$Version" }
    $toml = Join-Path $root 'Cargo.toml'
    $text = [IO.File]::ReadAllText($toml)
    $re = [regex]'(?m)^version\s*=\s*"[^"]+"'
    $text = $re.Replace($text, "version = `"$Version`"", 1)
    [IO.File]::WriteAllText($toml, $text, (New-Object System.Text.UTF8Encoding $false))
    Write-Host "Cargo.toml 版本号改成 $Version"
    # 顺便更新 Cargo.lock 里本包的版本号
    cargo metadata --format-version 1 --no-deps *> $null
}
$m = Select-String -Path (Join-Path $root 'Cargo.toml') -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
if (-not $m) { throw 'Cargo.toml 里没找到 version' }
$version = $m.Matches[0].Groups[1].Value

if (-not $SkipBuild) {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release 失败' }
}
$exe = Join-Path $root 'target\release\pingfeng.exe'
if (-not (Test-Path $exe)) { throw "没有 $exe，先编译" }

function Find-Makensis {
    if ($Makensis) { return $Makensis }
    $cmd = Get-Command makensis -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }
    $dirs = @()
    if ($env:NSIS_HOME) { $dirs += $env:NSIS_HOME }
    foreach ($key in 'HKLM:\SOFTWARE\WOW6432Node\NSIS', 'HKLM:\SOFTWARE\NSIS') {
        $v = (Get-ItemProperty $key -ErrorAction SilentlyContinue).'(default)'
        if ($v) { $dirs += $v }
    }
    $dirs += (Join-Path ${env:ProgramFiles(x86)} 'NSIS'), (Join-Path $env:ProgramFiles 'NSIS')
    foreach ($d in $dirs) {
        $p = Join-Path $d 'makensis.exe'
        if (Test-Path $p) { return $p }
    }
    throw '没找到 makensis.exe：装 NSIS 3，或用 -Makensis 指定路径'
}
$makensisExe = Find-Makensis

$dist = Join-Path $root 'target\dist'
New-Item -ItemType Directory -Force $dist | Out-Null
$out = Join-Path $dist "pingfeng-setup-$version.exe"

& $makensisExe /V2 /INPUTCHARSET UTF8 "/DVERSION=$version" "/DEXE=$exe" "/DOUTFILE=$out" (Join-Path $root 'installer\pingfeng.nsi')
if ($LASTEXITCODE -ne 0) { throw 'makensis 失败' }

$size = [math]::Round((Get-Item $out).Length / 1KB)
Write-Host "安装包：$out（$size KB）"

# 便携版：exe + 使用说明，解压到任意文件夹即可运行
$stage = Join-Path $dist "pingfeng-$version"
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe (Join-Path $stage 'pingfeng.exe')
Copy-Item (Join-Path $root 'installer\portable-readme.txt') (Join-Path $stage '使用说明.txt')
$zip = Join-Path $dist "pingfeng-portable-$version.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path $stage -DestinationPath $zip
Remove-Item -Recurse -Force $stage
$zsize = [math]::Round((Get-Item $zip).Length / 1KB)
Write-Host "便携版：$zip（$zsize KB）"
