# Usage: setup.ps1 SellerClaw-Setup.exe [-Signed]
# Installs without a window and without administrator's rights, looks at what is there, and removes it
# from under a running program: once so that the agent stays, once with everything it keeps.
# With -Signed also at the signatures: the installer's compiler does not say when the uninstaller's failed.
# For a system with WSL that may be thrown away.
param([Parameter(Mandatory)] [string] $Setup, [switch] $Signed)
$ErrorActionPreference = 'Stop'
$env:WSL_UTF8 = '1'
$env:SELLERCLAW_DESKTOP_VERBOSE = '1'
$folder = "$env:LOCALAPPDATA\SellerClaw"
$data = "$env:LOCALAPPDATA\ai.sellerclaw.desktop"

function Run($File, $Arguments) {
    $process = Start-Process $File $Arguments -PassThru
    $null = $process.Handle # without it the code of a quick process is lost
    if (-not $process.WaitForExit(300000)) { throw "$File $Arguments still runs after five minutes" }
    if ($process.ExitCode -ne 0) { throw "$File $Arguments ended with $($process.ExitCode)" }
}

function Install {
    Run $Setup '/S'
    foreach ($file in 'sellerclaw-desktop.exe', 'uninstall.exe', 'engine\sellerclaw-engine-x86_64.tar.gz') {
        if (-not (Test-Path "$folder\$file")) { throw "$file is not installed" }
    }
}

# `_?=` keeps the uninstaller where it is, or it would copy itself away and answer at once.
function Uninstall($Arguments) {
    $program = Start-Process "$folder\sellerclaw-desktop.exe" '--background' -PassThru
    if ($program.WaitForExit(10000)) { throw "the program ended by itself with $($program.ExitCode)" }
    Run "$folder\uninstall.exe" ($Arguments + "_?=$folder")
    if (-not $program.HasExited) { throw 'the program still runs' }
    if (Test-Path "$folder\sellerclaw-desktop.exe") { throw 'the program is still there' }
    if (Test-Path "$folder\engine\sellerclaw-engine-x86_64.tar.gz") { throw 'the engine is still there' }
}

Install
if ($Signed) {
    & "$PSScriptRoot\..\windows\check.ps1" $Setup "$folder\sellerclaw-desktop.exe" "$folder\uninstall.exe"
}
# Who starts WSL, and when.
$started = "SELECT * FROM __InstanceCreationEvent WITHIN 0.1 WHERE TargetInstance ISA 'Win32_Process' AND TargetInstance.Name LIKE 'wsl%'"
Register-CimIndicationEvent -Query $started -SourceIdentifier wsl

# Rarely the agent's Linux ran again after the uninstaller had seen it end, and only when it was new.
foreach ($round in 1..6) {
    if ($round -gt 1) {
        Install
        wsl.exe --unregister SellerClaw
        wsl.exe --shutdown
    }
    # The agent's Linux as the program makes it (core\src\engine\wsl). An agent is not needed to see it go.
    New-Item -ItemType Directory -Force $data | Out-Null
    wsl.exe --import SellerClaw "$data\engine" "$folder\engine\sellerclaw-engine-x86_64.tar.gz" --version 2
    if ($LASTEXITCODE -ne 0) { throw 'the engine did not come up' }
    Copy-Item "$PSScriptRoot\..\..\engine\wsl\VERSION" "$data\engine-version"
    wsl.exe -d SellerClaw -u root --exec /bin/true
    "round $round, $([DateTime]::UtcNow.ToString('o'))"
    Uninstall @('/S')
    "gone, $([DateTime]::UtcNow.ToString('o'))"
    if (@(wsl.exe --list --quiet) -notcontains 'SellerClaw') { throw 'the agent went with the program' }
    $runs = $false
    foreach ($look in 1..8) {
        if (@(wsl.exe --list --running --quiet) -contains 'SellerClaw') { $runs = $true; "runs, $([DateTime]::UtcNow.ToString('o'))"; break }
        Start-Sleep 1
    }
    if ($runs) { wsl.exe -d SellerClaw -u root --exec /bin/ps -o pid,ppid,etime,args }
    Get-Event -SourceIdentifier wsl -ErrorAction SilentlyContinue | ForEach-Object {
        $new = $_.SourceEventArgs.NewEvent.TargetInstance
        "$($new.CreationDate.ToUniversalTime().ToString('o')) $($new.ParentProcessId) > $($new.ProcessId) $($new.CommandLine)"
        Remove-Event -EventIdentifier $_.EventIdentifier
    }
    Get-Content "$data\program*.log" -ErrorAction Continue
    Remove-Item "$data\program*.log" -ErrorAction Continue
    if ($runs) { throw 'the agent still runs' }
}

Install
Uninstall @('/S', '/DELETEAPPDATA')
if (@(wsl.exe --list --quiet) -contains 'SellerClaw') { throw 'the agent is still there' }
if (Test-Path $data) { throw "left behind: $(Get-ChildItem -Recurse -Name $data)" }
