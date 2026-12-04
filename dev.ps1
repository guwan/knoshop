# knoshop 本地开发启动脚本
# 用法：
#   .\dev.ps1            # 交互询问是否打包前端（默认是），然后启动
#   .\dev.ps1 -Web       # 跳过询问，直接打包前端再启动
#   .\dev.ps1 -NoWeb     # 跳过询问，不打包，直接启动
#   .\dev.ps1 -Port 9000 -BindHost 0.0.0.0
[CmdletBinding()]
param(
    [int]$Port = 8899,
    [string]$BindHost = '127.0.0.1',
    [switch]$Web,     # 强制打包前端
    [switch]$NoWeb    # 强制跳过前端
)

$ErrorActionPreference = 'Stop'
$RepoRoot  = $PSScriptRoot
$WebDir    = Join-Path (Split-Path -Parent $RepoRoot) 'knoshop-web'
$AssetsWeb = Join-Path $RepoRoot 'assets\web'
Set-Location $RepoRoot

function Test-Command([string]$Name) {
    [bool](Get-Command $Name -ErrorAction SilentlyContinue)
}

# ---- 1) 是否打包 knoshop-web 资源（默认是） ----
$doWeb = $true
if ($NoWeb) {
    $doWeb = $false
}
elseif (-not $Web) {
    $answer = Read-Host '是否打包 knoshop-web 前端资源到 assets/web？[Y/n]'
    if ($answer -match '^[nN]') { $doWeb = $false }
}

if ($doWeb -and -not (Test-Path (Join-Path $WebDir 'package.json'))) {
    Write-Warning "未找到前端工程 $WebDir ，跳过打包（将使用现有 assets/web，若有）"
    $doWeb = $false
}
if ($doWeb -and -not (Test-Command 'pnpm')) {
    Write-Warning '未找到 pnpm 命令，跳过打包（将使用现有 assets/web，若有）'
    $doWeb = $false
}

if ($doWeb) {
    Write-Host '==> pnpm build (knoshop-web) ...'
    Push-Location $WebDir
    try {
        pnpm build
        if ($LASTEXITCODE -ne 0) { throw "pnpm build 失败（退出码 $LASTEXITCODE）" }
    }
    finally { Pop-Location }

    if (-not (Test-Path (Join-Path $WebDir 'dist\index.html'))) {
        throw '前端构建产物缺失：knoshop-web/dist/index.html'
    }

    New-Item -ItemType Directory -Force -Path $AssetsWeb | Out-Null
    Get-ChildItem $AssetsWeb -Force -ErrorAction SilentlyContinue |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force }
    Copy-Item (Join-Path $WebDir 'dist\*') $AssetsWeb -Recurse -Force
    Write-Host "==> 前端资源已打包到 $AssetsWeb"
}

if (-not (Test-Path (Join-Path $AssetsWeb 'index.html'))) {
    Write-Warning 'assets/web 中没有前端资源，服务可启动但页面需走前端 dev server（pnpm dev）'
}

# ---- 2) 启动 knoshop ----
if (-not (Test-Command 'cargo')) {
    Write-Error '未找到 cargo，请先安装 Rust 工具链（rustup）'
    exit 1
}

Write-Host "==> cargo run -- serve --dev --host $BindHost --port $Port"
cargo run -- serve --dev --host $BindHost --port $Port
exit $LASTEXITCODE
