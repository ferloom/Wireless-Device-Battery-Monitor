param(
    [Parameter(Mandatory = $true)]
    [string]$RustRoot,
    [string]$BuildRoot = 'D:\RustBuildCache\BatteryHub',
    [switch]$Offline,
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$CargoArgs
)

# Use an existing minimal rustup installation and MSVC/Windows SDK without changing user PATH.
# Keep intermediate files on the same D drive as the project, at a short path for link.exe.
$ErrorActionPreference = 'Stop'
$taskRepo = Split-Path -Parent $PSScriptRoot
$taskRustRoot = (Resolve-Path -LiteralPath $RustRoot).Path
$env:CARGO_HOME = Join-Path $taskRustRoot 'cargo'
$env:RUSTUP_HOME = Join-Path $taskRustRoot 'rustup'
$env:RUSTUP_TOOLCHAIN = '1.99.0-x86_64-pc-windows-msvc'
$taskCargo = Join-Path $env:CARGO_HOME 'bin\cargo.exe'
if (!(Test-Path -LiteralPath $taskCargo)) { throw "Cargo not found: $taskCargo" }
$env:CARGO_TARGET_DIR = [IO.Path]::GetFullPath((Join-Path $BuildRoot 'target'))
$taskTemp = [IO.Path]::GetFullPath((Join-Path $BuildRoot 'temp'))
New-Item -ItemType Directory -Force -Path $env:CARGO_TARGET_DIR, $taskTemp | Out-Null
$env:TEMP = $taskTemp
$env:TMP = $taskTemp
$env:CARGO_INCREMENTAL = '0'

$taskVswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
if (!(Test-Path -LiteralPath $taskVswhere)) { throw 'Visual Studio Installer/vswhere is missing.' }
$taskVs = & $taskVswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$taskVs) { throw 'MSVC x64 build tools are missing.' }
$taskVc = Get-ChildItem -LiteralPath (Join-Path $taskVs 'VC\Tools\MSVC') -Directory | Sort-Object Name -Descending | Select-Object -First 1
$taskSdkRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10'
$taskSdk = Get-ChildItem -LiteralPath (Join-Path $taskSdkRoot 'Lib') -Directory |
    Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'um\x64\kernel32.lib') } |
    Sort-Object Name -Descending | Select-Object -First 1
if (!$taskVc -or !$taskSdk) { throw 'MSVC or Windows SDK libraries are missing.' }
$taskSdkInclude = Join-Path $taskSdkRoot "Include\$($taskSdk.Name)"
$env:PATH = (Join-Path $env:CARGO_HOME 'bin') + ';' + (Join-Path $taskVc.FullName 'bin\Hostx64\x64') + ';' + (Join-Path $taskSdkRoot "bin\$($taskSdk.Name)\x64") + ';' + $env:PATH
$env:LIB = (Join-Path $taskVc.FullName 'lib\x64') + ';' + (Join-Path $taskSdk.FullName 'um\x64') + ';' + (Join-Path $taskSdk.FullName 'ucrt\x64')
$env:INCLUDE = (Join-Path $taskVc.FullName 'include') + ';' + (Join-Path $taskSdkInclude 'um') + ';' + (Join-Path $taskSdkInclude 'shared') + ';' + (Join-Path $taskSdkInclude 'ucrt')
$env:BH_PAYLOAD_DIR = Join-Path $env:CARGO_TARGET_DIR 'release'
if (!$CargoArgs) { $CargoArgs = @('build', '--release', '--locked', '--bins') }
if ($Offline) { $CargoArgs = @('--offline') + $CargoArgs }

Push-Location -LiteralPath $taskRepo
try {
    & $taskCargo @CargoArgs
    $taskResult = $LASTEXITCODE
} finally {
    Pop-Location
}
exit $taskResult
