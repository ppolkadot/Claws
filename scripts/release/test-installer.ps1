param(
    [Parameter(Mandatory)][string]$Installer,
    [Parameter(Mandatory)][string]$Version
)

$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted' -or
    $env:RUNNER_OS -ne 'Windows' -or -not $env:RUNNER_TEMP) {
    throw 'Installer smoke tests are only for disposable GitHub-hosted Windows runners.'
}
$Installer = (Resolve-Path -LiteralPath $Installer).Path
$dir = Join-Path $env:RUNNER_TEMP "claws-smoke-$([guid]::NewGuid())"
$installDir = Join-Path $dir 'installed'
$app = Join-Path $installDir 'claws.exe'
$data = Join-Path $env:APPDATA 'dev.claws.downloader'
$settings = Join-Path $data 'settings.json'
$old = Join-Path $dir 'Claws_1.0.9f_x64-setup.exe'
if ((Test-Path -LiteralPath $data) -or (Get-Process claws -ErrorAction SilentlyContinue)) {
    throw 'A Claws profile or process already exists on this runner.'
}
New-Item -ItemType Directory -Path $dir | Out-Null

function Run-Installer([string]$Path, [string]$Arguments) {
    $p = Start-Process -FilePath $Path -ArgumentList $Arguments -WindowStyle Hidden -PassThru
    try {
        if (-not $p.WaitForExit(120000)) {
            $p.Kill()
            throw "Timed out: $Path"
        }
        if ($p.ExitCode -ne 0) { throw "Installer exit code $($p.ExitCode): $Path" }
    } finally { $p.Dispose() }
}

function Assert-Version([string]$Expected, [string]$ExpectedHash) {
    $f = (Get-Item -LiteralPath $app).VersionInfo
    $found = "$($f.FileMajorPart).$($f.FileMinorPart).$($f.FileBuildPart)"
    if ($found -ne $Expected) { throw "Expected Claws $Expected; installed $found." }
    if ($ExpectedHash -and (Get-FileHash -LiteralPath $app -Algorithm SHA256).Hash -ne $ExpectedHash) {
        throw "Installed executable does not match the clean $Expected baseline."
    }
}

# The app also owns a single-instance helper window; match the real title and process.
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;

public static class ClawsSmokeWindow {
    private delegate bool EnumProc(IntPtr hwnd, IntPtr param);
    [DllImport("user32.dll")] private static extern bool EnumWindows(EnumProc callback, IntPtr param);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint processId);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] private static extern int GetWindowText(IntPtr hwnd, StringBuilder text, int count);
    [DllImport("user32.dll", EntryPoint = "PostMessageW", SetLastError = true)] private static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr wparam, IntPtr lparam);

    public static IntPtr Find(uint processId) {
        IntPtr match = IntPtr.Zero;
        EnumWindows(delegate(IntPtr hwnd, IntPtr param) {
            uint owner;
            GetWindowThreadProcessId(hwnd, out owner);
            if (owner != processId || !IsWindowVisible(hwnd)) return true;
            StringBuilder title = new StringBuilder(256);
            GetWindowText(hwnd, title, title.Capacity);
            if (!String.Equals(title.ToString(), "Claws", StringComparison.Ordinal)) return true;
            match = hwnd;
            return false;
        }, IntPtr.Zero);
        return match;
    }

    public static bool Close(IntPtr hwnd) {
        return hwnd != IntPtr.Zero && PostMessage(hwnd, 0x0010, IntPtr.Zero, IntPtr.Zero);
    }
}
'@

function Launch-And-Close([switch]$OnFreshProfile) {
    # Use the actual visible app window, not the first window returned by Process.
    $p = Start-Process -FilePath $app -WindowStyle Normal -PassThru
    try {
        $deadline = [DateTime]::UtcNow.AddSeconds(35)
        do {
            Start-Sleep -Milliseconds 250
            $p.Refresh()
            if ($p.HasExited) { throw "Claws quit before its window appeared: $($p.ExitCode)." }
            $window = [ClawsSmokeWindow]::Find([uint32]$p.Id)
        } until ($window -ne [IntPtr]::Zero -or [DateTime]::UtcNow -ge $deadline)
        if ($window -eq [IntPtr]::Zero) {
            throw "Claws main window did not appear within 35 seconds."
        }
        if (-not [ClawsSmokeWindow]::Close($window)) { throw 'Could not close the Claws window.' }
        if ($OnFreshProfile) {
            # With defaults, closing can leave the app in the tray. Accept exit or a
            # hidden window, then stop this exact smoke process before uninstalling.
            $deadline = [DateTime]::UtcNow.AddSeconds(15)
            do {
                Start-Sleep -Milliseconds 200
                $p.Refresh()
            } until ($p.HasExited -or [ClawsSmokeWindow]::Find([uint32]$p.Id) -eq [IntPtr]::Zero -or
                [DateTime]::UtcNow -ge $deadline)
            if (($p.HasExited -and $p.ExitCode -ne 0) -or
                (-not $p.HasExited -and [ClawsSmokeWindow]::Find([uint32]$p.Id) -ne [IntPtr]::Zero)) {
                throw 'Closing the fresh Claws window neither exited nor hid it normally.'
            }
        } elseif (-not $p.WaitForExit(30000) -or $p.ExitCode -ne 0) {
            throw 'Claws did not exit cleanly after closing its window.'
        }
    } finally {
        if (-not $p.HasExited) { $p.Kill(); $p.WaitForExit() }
        $p.Dispose()
    }
}

function Remove-InstalledApp {
    Run-Installer (Join-Path $installDir 'uninstall.exe') '/S'
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ((Test-Path -LiteralPath $app) -and [DateTime]::UtcNow -lt $deadline) {
        Start-Sleep -Milliseconds 200
    }
    if (Test-Path -LiteralPath $app) { throw 'Claws binary remained after uninstall.' }
}

$d = "/S /D=$installDir"
Run-Installer $Installer $d
Assert-Version $Version
$candidateExeHash = (Get-FileHash -LiteralPath $app -Algorithm SHA256).Hash
Launch-And-Close -OnFreshProfile
Remove-InstalledApp
Write-Host "Clean install, startup and uninstall: $Version"

$ProgressPreference = 'SilentlyContinue'
Invoke-WebRequest -Uri 'https://github.com/ppolkadot/Claws/releases/download/v1.0.9f/Claws_1.0.9f_x64-setup.exe' -OutFile $old
if ((Get-FileHash -LiteralPath $old -Algorithm SHA256).Hash -ne '091860cf9a2321af799e4d32e89e89213d3016b0c6b6b69ee939aab3b5f841fb') {
    throw 'Published rollback installer did not match its pinned SHA-256.'
}
Run-Installer $old $d
Assert-Version '1.0.9'
$legacyExeHash = (Get-FileHash -LiteralPath $app -Algorithm SHA256).Hash
New-Item -ItemType Directory -Path $data -Force | Out-Null
[IO.File]::WriteAllText($settings, (@{
    schemaVersion = 2
    keepRunning = $false
    quickOpenShortcut = 'off'
    theme = 'light'
    outputDir = (Join-Path $dir 'downloads')
} | ConvertTo-Json -Compress), [Text.UTF8Encoding]::new($false))
$queue = Join-Path $data 'queue.json'
$history = Join-Path $data 'history.json'
$fixtureDir = Join-Path $dir 'downloads'
New-Item -ItemType Directory -Path $fixtureDir | Out-Null
$kept = Join-Path $fixtureDir 'smoke-transcript.txt'
[IO.File]::WriteAllText($kept, 'synthetic release fixture', [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText($queue, @'
{"schemaVersion":3,"revision":4,"jobs":[{"id":"smoke-paused","url":"https://example.invalid/paused","title":"Release smoke: paused","options":{"mode":"video","maxHeight":720,"audioFormat":"mp3","subtitleLangs":[],"autoSubs":false,"embedSubs":false,"fastSave":false},"status":"paused","progress":0.25,"progressKnown":true,"downloadedBytes":100,"totalBytes":400,"createdAt":1,"revision":4}]}
'@, [Text.UTF8Encoding]::new($false))
[IO.File]::WriteAllText($history, (ConvertTo-Json -InputObject @(@{
    id = 'smoke-history'; title = 'Release smoke: transcript'; url = 'https://example.invalid/transcript'
    filePath = $kept; mode = 'transcript'; quality = 'TXT'; finishedAt = 2
}) -Compress), [Text.UTF8Encoding]::new($false))
$keptHash = (Get-FileHash -LiteralPath $kept -Algorithm SHA256).Hash

function Assert-PreservedState {
    $s = Get-Content -LiteralPath $settings -Raw -Encoding UTF8 | ConvertFrom-Json
    $q = Get-Content -LiteralPath $queue -Raw -Encoding UTF8 | ConvertFrom-Json
    $h = Get-Content -LiteralPath $history -Raw -Encoding UTF8 | ConvertFrom-Json -NoEnumerate
    $job = @($q.jobs | Where-Object id -eq 'smoke-paused')
    $entry = @($h | Where-Object id -eq 'smoke-history')
    if ($s.schemaVersion -ne 2 -or $s.keepRunning -ne $false -or $s.theme -ne 'light' -or
        $s.outputDir -ne $fixtureDir -or $q.schemaVersion -ne 3 -or
        $q.jobs -isnot [array] -or $h -isnot [array] -or $job.Count -ne 1 -or
        $job[0].status -ne 'paused' -or $job[0].options.maxHeight -ne 720 -or
        $job[0].progress -ne 0.25 -or $job[0].downloadedBytes -ne 100 -or $job[0].totalBytes -ne 400 -or
        $entry.Count -ne 1 -or $entry[0].filePath -ne $kept -or
        (Get-FileHash -LiteralPath $kept -Algorithm SHA256).Hash -ne $keptHash) {
        throw 'The fixture settings, paused job, Library record, or saved file changed.'
    }
}

Launch-And-Close
Assert-PreservedState

Run-Installer $Installer $d
Assert-Version $Version $candidateExeHash
Launch-And-Close
Assert-PreservedState
Write-Host "Upgrade: 1.0.9 -> $Version (startup, clean exit and saved state verified)"

Run-Installer $old $d
Assert-Version '1.0.9' $legacyExeHash
Launch-And-Close
Assert-PreservedState
Write-Host "Rollback: $Version -> 1.0.9 (startup, clean exit and saved state verified)"

Run-Installer $Installer $d
Assert-Version $Version $candidateExeHash
Launch-And-Close
Assert-PreservedState
Remove-InstalledApp
Write-Host "Re-upgrade: 1.0.9 -> $Version (startup, clean exit and saved state verified)"
