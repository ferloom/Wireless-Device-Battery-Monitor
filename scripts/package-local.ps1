param(
    [string]$BuildRoot = 'D:\RustBuildCache\BatteryHub',
    [Parameter(Mandatory = $true)]
    [string]$RustRoot,
    [Parameter(Mandatory = $true)]
    [string[]]$Validation,
    [string[]]$BuildCommands,
    [string]$DiagnosticReport,
    [ValidatePattern('^[a-z0-9][a-z0-9-]*$')]
    [string]$Variant = 'tray-space-fix'
)

$ErrorActionPreference = 'Stop'
$taskRepo = Split-Path -Parent $PSScriptRoot
$taskVersion = (Get-Content -LiteralPath (Join-Path $taskRepo 'VERSION') -Raw).Trim()
$taskStamp = Get-Date -Format 'yyyyMMdd-HHmmss'
$taskName = "BatteryHub-$taskVersion-$Variant-local-$taskStamp"
$taskOut = Join-Path $taskRepo "release\$taskName"
$taskBuilt = Join-Path $BuildRoot 'target\release'
$taskFiles = @{
    'batteryhub-taskbar.exe' = 'batteryhub-taskbar.exe'
    'batteryhub-json.exe' = 'batteryhub-json.exe'
    'BatteryHub-Taskbar-Setup.exe' = "BatteryHub-Taskbar-Setup-v$taskVersion-$Variant-local.exe"
}
foreach ($taskFile in $taskFiles.Keys) {
    if (!(Test-Path -LiteralPath (Join-Path $taskBuilt $taskFile))) { throw "Missing build output: $taskFile" }
}
New-Item -ItemType Directory -Path $taskOut | Out-Null
foreach ($taskFile in $taskFiles.Keys) {
    Copy-Item -LiteralPath (Join-Path $taskBuilt $taskFile) -Destination (Join-Path $taskOut $taskFiles[$taskFile])
}
Copy-Item -LiteralPath (Join-Path $taskRepo 'LICENSE') -Destination $taskOut
if (Test-Path -LiteralPath (Join-Path $taskRepo 'assets/pawnio/COPYING')) {
    Copy-Item -LiteralPath (Join-Path $taskRepo 'assets/pawnio/COPYING') -Destination (Join-Path $taskOut 'PawnIO-COPYING.txt')
    Copy-Item -LiteralPath (Join-Path $taskRepo 'assets/pawnio/README') -Destination (Join-Path $taskOut 'PawnIO-README.txt')
}
if ($DiagnosticReport) {
    Copy-Item -LiteralPath $DiagnosticReport -Destination (Join-Path $taskOut 'HID-READ-RESULT.txt')
}

# Preserve all source files, including dot-directories. Never archive build caches or the
# destination itself. Preserve the whole modified worktree, including untracked source files.
$taskSource = @([IO.Directory]::EnumerateFiles($taskRepo, '*', [IO.SearchOption]::AllDirectories) |
    Where-Object {
        $taskRelative = [IO.Path]::GetRelativePath($taskRepo, $_).Replace('\', '/')
        $taskRelative -notmatch '^(release|target|\.build-temp|\.build-target|\.build-codex|\.git)/' -and
        $taskRelative -notmatch '^installer/target/'
    } | Sort-Object)
$taskSourceSums = foreach ($taskFile in $taskSource) {
    $taskRelative = [IO.Path]::GetRelativePath($taskRepo, $taskFile).Replace('\', '/')
    '{0}  {1}' -f (Get-FileHash -LiteralPath $taskFile -Algorithm SHA256).Hash.ToLowerInvariant(), $taskRelative
}
[IO.File]::WriteAllLines((Join-Path $taskOut 'SOURCE-SHA256SUMS.txt'), [string[]]$taskSourceSums, [Text.UTF8Encoding]::new($false))
$taskArchivePath = Join-Path $taskOut "$taskName-source.zip"
$taskArchive = [IO.Compression.ZipFile]::Open($taskArchivePath, [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($taskFile in $taskSource) {
        $taskRelative = [IO.Path]::GetRelativePath($taskRepo, $taskFile).Replace('\', '/')
        [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($taskArchive, $taskFile, $taskRelative, [IO.Compression.CompressionLevel]::Optimal) | Out-Null
    }
} finally {
    $taskArchive.Dispose()
}

$taskCommands = if ($BuildCommands) { $BuildCommands } else { @(
    "& .\scripts\build-local.ps1 -RustRoot '$RustRoot' -BuildRoot '$BuildRoot' -Offline -CargoArgs @('build','--release','--locked','--bins')"
    "& .\scripts\build-local.ps1 -RustRoot '$RustRoot' -BuildRoot '$BuildRoot' -Offline -CargoArgs @('build','--release','--locked','--manifest-path','installer/Cargo.toml')"
) }
$taskRustc = Join-Path $RustRoot 'rustup\toolchains\1.99.0-x86_64-pc-windows-msvc\bin\rustc.exe'
$taskCargo = Join-Path $RustRoot 'rustup\toolchains\1.99.0-x86_64-pc-windows-msvc\bin\cargo.exe'
$taskCommit = $null
$taskBranch = $null
$taskRemote = $null
$taskUpstreamCommit = $null
$taskStatus = @()
if (Test-Path -LiteralPath (Join-Path $taskRepo '.git')) {
    $env:GIT_OPTIONAL_LOCKS = '0'
    $taskCommit = (& git -C $taskRepo rev-parse HEAD).Trim()
    if ($LASTEXITCODE) { throw 'Cannot read source commit' }
    $taskBranch = (& git -C $taskRepo branch --show-current).Trim()
    $taskRemote = (& git -C $taskRepo remote get-url origin).Trim()
    $taskStatus = @(& git -C $taskRepo -c core.quotePath=false status --porcelain=v1 --untracked-files=all)
    if ($LASTEXITCODE) { throw 'Cannot read source status' }
    $taskUpstreamCommit = & git -C $taskRepo rev-parse --verify refs/remotes/upstream/main 2>$null
    if ($LASTEXITCODE) { $taskUpstreamCommit = $null }
}
$taskRecord = [ordered]@{
    product = 'BatteryHub Taskbar'
    version = $taskVersion
    cargo_package_version = '1.0.1'
    channel = 'local'
    variant = "windows-x64-msvc-$Variant"
    source_directory = $taskRepo
    source_commit = $taskCommit
    source_branch = $taskBranch
    source_remote = $taskRemote
    source_upstream_commit = $taskUpstreamCommit
    source_state = $(if ($taskStatus.Count) { 'Git worktree; source snapshot includes all local modifications' } elseif ($taskCommit) { 'Clean Git commit; source snapshot included' } else { 'source archive without Git metadata' })
    worktree_dirty = $taskStatus.Count -gt 0
    worktree_status = $taskStatus
    source_snapshot = [IO.Path]::GetFileName($taskArchivePath)
    source_file_count = $taskSource.Count
    packaged_at = (Get-Date).ToString('o')
    binary_build_times = @($taskFiles.Keys | Sort-Object | ForEach-Object {
        $taskBinary = Get-Item -LiteralPath (Join-Path $taskBuilt $_)
        @{ name = $taskBinary.Name; last_write_time = $taskBinary.LastWriteTime.ToString('o') }
    })
    host = [Environment]::OSVersion.VersionString
    rustc = (& $taskRustc --version)
    cargo = (& $taskCargo --version)
    msvc = '14.44.35207'
    windows_sdk = '10.0.19041.0'
    rust_root = $RustRoot
    build_root = $BuildRoot
    build_commands = $taskCommands
    validation = $Validation
    runtime = 'Windows x64; MSVC CRT linked statically by .cargo/config.toml'
    ui_validation = 'Off-screen Win32 tests check persistent task-list regions BEFORE application repair, plus placement, style and cross-process restoration. scripts/test-native-recovery.ps1 also verifies the shipped EXE restores orphaned native window space. Real Explorer/third-party desktop expansion/collapse still needs verification with this build.'
    signature = 'Unsigned local build'
}
$taskRecord | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $taskOut 'BUILD-INFO.json') -Encoding utf8
$taskReadme = @(
    "BatteryHub $taskVersion 本地任务栏持续占位、样式保持与 X87 电量适配修复版"
    "构建变体：$Variant"
    ''
    '直接使用：退出正在运行的 BatteryHub 后，运行本目录的 batteryhub-taskbar.exe。'
    '安装/更新：运行 BatteryHub-Taskbar-Setup 安装包。此打包过程没有安装或替换现有程序。'
    ''
    '窗口布局：参考 TrafficMonitor 的传统任务栏适配，改为调整内部 MSTaskSwWClass / MSTaskListWClass，保留外层 ReBar / WorkerW 的尺寸；新增持续窗口绘制边界，在 Explorer 临时扩宽、BatteryHub 尚未处理布局消息时仍保留组件空间。组件变窄、隐藏或正常退出时归还空间，并恢复原有区域。窗口变宽时继续合并提交图像、尺寸与位置。'
    '研究与适用范围：源码快照 docs/taskbar-space-investigation-20261203.md 记录查阅来源、与上一包的区别及验证边界。Windows 11 XAML 任务栏继续使用原有独立适配。'
    '空间恢复：原生任务栏占位期间可能显示同名的无界面恢复实例；主程序异常结束时它通过管道关闭检测恢复任务列表区域并退出，不写额外恢复文件。'
    '样式保持：托盘布局过渡和未知探测结果不再立刻触发圆环；仅在布局稳定并持续确认空间不足后临时压缩，空间恢复后回到所选样式。手动切换圆环或紧凑样式立即清除旧压缩状态。托盘弹出层跨越任务栏的内容不计作任务按钮。'
    '上游 2.4 样式适配：临时压缩同时兼容圆环、百分比和电量条组合，恢复空间后保留所选组合；修改百分比、电量条或字号时重新计算宽度。CPU 温度驱动仅在用户从菜单开启并确认后安装。'
    'X87 电量：通过 0x10 的 manufacturer=2、product=5 识别 FEFE 共用接收器；改用专用 0x37 七包只读查询，取首包字节 3，设备信息作为备用。零电量占位不影响型号识别；识别后超时不会切回通用 20 01；协议选择按接收器分别缓存。'
    '与参考项目相同，不通过强制电量只能下降来掩盖真实设备读数；99% 回到 100% 是否涉及固件估算仍需结合报文判断。'
    ''
    '检查结论：'
) + $Validation + @(
    ''
    '本次合并后的真实桌面效果仍需使用此版本核验，重点检查托盘展开/收起、快速开关应用窗口及圆环/百分比/电量条组合。'
    '使用 D 盘 Rust 工具链与构建缓存，未新增 C 盘工具链安装，也未执行 C 盘清理。'
    ''
    'BUILD-INFO.json 记录工具链、构建命令和验证结论。source.zip 是本次源码快照；SOURCE-SHA256SUMS.txt 记录快照内各文件校验值。'
    'SHA256SUMS.txt 记录本目录交付文件校验值。此版本是未签名的本地修改构建。'
)
$taskReadme | Set-Content -LiteralPath (Join-Path $taskOut '使用与构建说明.txt') -Encoding utf8
$taskSums = Get-ChildItem -LiteralPath $taskOut -File | Sort-Object Name | ForEach-Object {
    '{0}  {1}' -f (Get-FileHash -LiteralPath $_.FullName -Algorithm SHA256).Hash.ToLowerInvariant(), $_.Name
}
$taskSums | Set-Content -LiteralPath (Join-Path $taskOut 'SHA256SUMS.txt') -Encoding utf8
Write-Output $taskOut
Get-ChildItem -LiteralPath $taskOut -File | Select-Object Name, Length
