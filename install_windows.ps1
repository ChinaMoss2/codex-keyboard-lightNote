# 在当前用户下部署已构建的 Rust 程序，注册登录启动项和 Codex Hook。
$ErrorActionPreference = 'Stop'
$build = Join-Path $PSScriptRoot 'rust\target\release\codex-keyboard.exe'
$directory = Join-Path $PSScriptRoot 'bin'
$binary = Join-Path $directory 'codex-keyboard.exe'
$startup = Join-Path ([Environment]::GetFolderPath('Startup')) 'Codex Keyboard LightNote.lnk'
if (-not (Test-Path -LiteralPath $build -PathType Leaf)) {
    throw '请先运行 cargo build --release --locked --manifest-path rust/Cargo.toml'
}
Get-Command python, codex -ErrorAction Stop | Out-Null
New-Item -ItemType Directory -Path $directory -Force | Out-Null

# 更新时只停止本项目目录中运行的服务，不影响其他副本。
Get-CimInstance Win32_Process -Filter "Name='codex-keyboard.exe'" |
    Where-Object { $_.ExecutablePath -eq $binary -and $_.CommandLine -match '\sdaemon(\s|$)' } |
    ForEach-Object {
        $process = Get-Process -Id $_.ProcessId
        Stop-Process -InputObject $process
        $process.WaitForExit()
    }
Copy-Item -LiteralPath $build -Destination $binary -Force
$daemon = Start-Process -FilePath $binary -ArgumentList 'daemon' -WindowStyle Hidden -PassThru
try {
    for ($i = 0; $i -lt 30; $i++) {
        Start-Sleep -Milliseconds 100
        if ($daemon.HasExited) { throw '后台服务启动失败，请检查是否已有其他副本正在运行。' }
        $status = & $binary status 2>$null
        if ($LASTEXITCODE -eq 0) { break }
    }
    if ($LASTEXITCODE -ne 0) { throw '后台服务未响应。' }
    $state = $status | ConvertFrom-Json
    if ($state.device_error) { Write-Warning $state.device_error }

    & python (Join-Path $PSScriptRoot 'install_hooks.py')
    if ($LASTEXITCODE -ne 0) { throw 'Codex Hook 安装失败。' }

    $shortcut = (New-Object -ComObject WScript.Shell).CreateShortcut($startup)
    $shortcut.TargetPath = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $escaped = $binary.Replace("'", "''")
    $shortcut.Arguments = "-NoProfile -NonInteractive -WindowStyle Hidden -Command `"Start-Process -WindowStyle Hidden -FilePath '$escaped' -ArgumentList daemon`""
    $shortcut.WorkingDirectory = $directory
    $shortcut.Save()
    Write-Output "键盘服务已启动，PID 为 $($daemon.Id)。登录启动项位于 $startup"
} catch {
    if (-not $daemon.HasExited) { Stop-Process -InputObject $daemon }
    throw
}
