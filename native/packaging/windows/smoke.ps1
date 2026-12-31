# Installs the Windows installer silently and uses Splice the way a person would, on WARP (the
# software Direct3D 12 adapter), with no sound card:
#
#   per-user install (no administrator) -> files, Start menu, uninstall entry, .splice file type
#   -> sample project converted and validated -> 1 s ProRes export probed -> editor's first
#   frame -> the sample opened through the registered .splice command, the exported clip decoded
#   in the source monitor -> upgrade to a newer version in place -> uninstall, with settings,
#   recovery files and projects still there -> all-users install and uninstall.
#
# Upgrading while Splice runs: cancelling at Setup's close-applications prompt, or a silent
# install told not to close it (/NOCLOSEAPPLICATIONS), must leave the installed version exactly
# as it was and working; the real upgrade then runs with Splice open (Setup closes it). With
# -PrefixSetup (an installer built from the script before that was fixed) the same two cases
# are run against it first and what they leave is reported, not asserted.
#
#   pwsh native/packaging/windows/smoke.ps1 -Setup Splice-0.2.0-alpha.1-windows-x64-setup.exe `
#       -NextSetup Splice-0.2.1-windows-x64-setup.exe -Version 0.2.0-alpha.1 -NextVersion 0.2.1 -Out DIR `
#       [-PrefixSetup Splice-0.1.1-prefix-setup.exe]
param(
    [Parameter(Mandatory)] [string] $Setup,
    [Parameter(Mandatory)] [string] $NextSetup,
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $NextVersion,
    [Parameter(Mandatory)] [string] $Out,
    [string] $PrefixSetup
)
$ErrorActionPreference = 'Stop'
$AppId = '{6C1E3F0A-5B2D-4C7E-9A41-2F8D3B6E7C15}_is1'
$env:SPLICE_GPU = 'software'
$env:WGPU_BACKEND = 'dx12'
$env:SPLICE_AUDIO_DEVICE = 'null'
# The editor's start-up timings; any wgpu validation error in a log fails the test.
$env:RUST_LOG = 'warn,splice_app::startup=info'
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$work = Join-Path $env:RUNNER_TEMP 'splice-smoke'
New-Item -ItemType Directory -Force $work | Out-Null

function Step($text) { Write-Host ''; Write-Host "== $text" }
function Fail($text) { throw "smoke: FAILED: $text" }
function Run-Setup($exe, [string[]] $extra, $log) {
    $argList = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$log") + $extra
    $code = Start-Bounded $exe $argList (Split-Path $exe -Leaf)
    if ($code) { Get-Content $log -Tail 30; Fail "$exe exited with $code" }
}
# Every installer and uninstaller run is capped: a dialog nobody can answer fails the test in
# minutes instead of holding the job until its timeout. Setup runs a second process (its .tmp),
# so the whole process tree is killed.
function Start-Bounded($exe, [string[]] $argList, $what, $seconds = 300) {
    $p = Start-Process $exe -ArgumentList $argList -PassThru
    $null = $p.Handle # keeps the exit code readable after the process ends
    if (!$p.WaitForExit($seconds * 1000)) {
        & taskkill.exe /T /F /PID $p.Id | Out-Null
        Fail "$what did not finish in $seconds s and was killed (a dialog waiting for an answer?)"
    }
    return $p.ExitCode
}
function Uninstall-Key($root) { "${root}:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$AppId" }
function Run-Uninstaller($root, $app) {
    $key = Get-ItemProperty (Uninstall-Key $root)
    $exe = $key.UninstallString.Trim('"')
    $code = Start-Bounded $exe @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART') 'the uninstaller'
    if ($code) { Fail "the uninstaller exited with $code" }
    # The uninstaller continues from a copy in %TEMP% and deletes itself last: wait for that,
    # then for the folder, which it removes once empty.
    $deadline = (Get-Date).AddSeconds(120)
    while ((Test-Path (Uninstall-Key $root)) -or (Test-Path (Join-Path $app 'splice-app.exe')) -or (Test-Path $exe) -or
        (Test-Path ([IO.Path]::ChangeExtension($exe, '.dat')))) {
        if ((Get-Date) -gt $deadline) { Fail 'the uninstaller did not finish in 120 s' }
        Start-Sleep -Milliseconds 500
    }
    $deadline = (Get-Date).AddSeconds(15)
    while ((Test-Path $app) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
    if (Test-Path $app) {
        Write-Host "left in $($app):"
        Get-ChildItem $app -Recurse -Force | ForEach-Object { Write-Host "  $($_.FullName) $($_.Length) $($_.LastWriteTime.ToString('o'))" }
        Fail "$app is still there after uninstalling"
    }
}
function Run-App($exe, [string[]] $arguments, $name) {
    $err = Join-Path $Out "$name.log"
    $p = Start-Process $exe -ArgumentList $arguments -RedirectStandardError $err -RedirectStandardOutput "$err.out" -PassThru
    $null = $p.Handle # keeps the exit code readable after the process ends
    if (!$p.WaitForExit(180000)) { $p.Kill(); Get-Content $err; Fail "$name did not finish in 180 s" }
    Get-Content $err
    if ($p.ExitCode) { Fail "$name exited with $($p.ExitCode)" }
    if (Select-String -Path $err -Pattern 'Validation Error' -Quiet) { Fail "wgpu reported a validation error ($name)" }
}
function Hashes($dir) {
    Get-ChildItem $dir -Recurse -File | Sort-Object FullName | ForEach-Object { "$($_.FullName) $((Get-FileHash $_.FullName).Hash)" }
}
function Quote($s) { '"' + $s + '"' }

Step "per-user install of $(Split-Path $Setup -Leaf)"
Run-Setup $Setup @('/CURRENTUSER', '/TASKS=associate') (Join-Path $Out 'install.log')
$app = Join-Path $env:LOCALAPPDATA 'Programs\Splice'
$files = @('splice-app.exe', 'splice.exe', 'splice-audio.exe', 'splice-aaf.exe', 'splice-interchange.exe',
    'splice-nleprojects.exe', 'splice-player.exe', 'splice-braw.exe', 'splice.ico', 'README.txt', 'licenses\README.txt',
    'licenses\SPLICE-LICENSE.txt', 'licenses\NOTICE', 'licenses\THIRD-PARTY-RUST.txt', 'licenses\ffmpeg\COPYING.LGPLv2.1',
    'licenses\ffmpeg\REPLACING-FFMPEG.txt', 'licenses\ffmpeg\source\windows-time.patch', 'licenses\fonts\egui-OFL.txt',
    'licenses\fonts\egui-UFL.txt', 'licenses\embedded\py-premiere-LICENSE.txt',
    'licenses\embedded\whisper.cpp-LICENSE.txt')
foreach ($f in $files) { if (!(Test-Path (Join-Path $app $f))) { Fail "$f was not installed" } }
# Splice's licence, its NOTICE and FFmpeg's LGPL, each the real text.
foreach ($check in @(
        @('licenses\SPLICE-LICENSE.txt', 'Apache License'),
        @('licenses\NOTICE', 'Copyright 2026 the Splice contributors'),
        @('licenses\NOTICE', 'GNU Lesser General Public License'),
        @('licenses\ffmpeg\COPYING.LGPLv2.1', 'GNU LESSER GENERAL PUBLIC LICENSE'))) {
    if (!(Select-String -Path (Join-Path $app $check[0]) -SimpleMatch -Quiet -Pattern $check[1])) {
        Fail "$($check[0]) does not say '$($check[1])'"
    }
}
foreach ($lib in 'avcodec', 'avformat', 'avutil', 'swresample', 'swscale') {
    if (@(Get-ChildItem $app -Filter "$lib-*.dll").Count -ne 1) { Fail "expected one $lib DLL beside the programs" }
}
if (!(Get-ChildItem (Join-Path $app 'licenses\ffmpeg\source') -Filter 'ffmpeg-*.tar.xz')) { Fail 'FFmpeg source missing' }
if (!(Select-String -Path (Join-Path $app 'licenses\embedded\py-premiere-LICENSE.txt') -Pattern 'Permission is hereby granted' -Quiet)) { Fail 'py-premiere notice incomplete' }
if (!(Select-String -Path (Join-Path $app 'licenses\ffmpeg\source\windows-time.patch') -Pattern 'Changed by the Splice project on' -Quiet)) { Fail 'the shipped patch has no change notice' }
# The notice's agreed statements, each a whole line (packaging/stage.py renders them).
$notice = Get-Content (Join-Path $app 'licenses\ffmpeg\REPLACING-FFMPEG.txt')
$ffmpegVersion = (Get-ChildItem (Join-Path $app 'licenses\ffmpeg\source') -Filter 'ffmpeg-*.tar.xz').Name -replace '^ffmpeg-', '' -replace '\.tar\.xz$', ''
foreach ($line in @('The source archive contains GPL-licensed components that this build does not enable.',
        "The Linux libraries are built from the unmodified FFmpeg $ffmpegVersion release.",
        'This package: Windows; its libraries include the windows-time.patch change above.')) {
    if ($notice -notcontains $line) { Fail "the FFmpeg notice lacks the line: $line" }
}
$lnk = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Splice.lnk'
if (!(Test-Path $lnk)) { Fail 'no Start menu shortcut' }
$target = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk).TargetPath
if ($target -ne (Join-Path $app 'splice-app.exe')) { Fail "the shortcut points at $target" }
$entry = Get-ItemProperty (Uninstall-Key 'HKCU')
if ($entry.DisplayVersion -ne $Version) { Fail "Add/Remove Programs says $($entry.DisplayVersion)" }
# Apps & features shows this icon: it must be a file that was installed (the programs carry none).
$shownIcon = ([string] $entry.DisplayIcon).Trim('"')
if ($shownIcon -ne (Join-Path $app 'splice.ico') -or !(Test-Path $shownIcon)) { Fail "Add/Remove Programs shows the icon '$shownIcon', not the installed splice.ico" }
Write-Host "installed $($entry.DisplayName) $($entry.DisplayVersion) in $app (per user)"
# What the next installer's folder check reads to recognise this installation.
Write-Host "uninstall key: $(Uninstall-Key 'HKCU')"
Write-Host "  Inno Setup: App Path = $($entry.'Inno Setup: App Path')"
Write-Host "  InstallLocation      = $($entry.InstallLocation)"
Write-Host "  UninstallString      = $($entry.UninstallString)"
if ($entry.'Inno Setup: App Path'.TrimEnd('\') -ne $app) { Fail "the uninstall key records $($entry.'Inno Setup: App Path'), not $app" }
& (Join-Path $app 'splice.exe') --version
if ($LASTEXITCODE) { Fail 'splice --version' }
# Its own Blackmagic RAW helper runs from the package, and asks for the library the user has to install.
& (Join-Path $app 'splice-braw.exe') --version
if ($LASTEXITCODE) { Fail 'splice-braw --version' }
$decoders = (& (Join-Path $app 'splice.exe') raw decoders) -join "`n"
if ($decoders -notmatch 'Install Blackmagic RAW') { Fail 'splice raw decoders does not say what to install for Blackmagic RAW' }
if (Get-ChildItem $app -Recurse -File | Where-Object { $_.Name -match 'standin|BlackmagicRawAPI' }) { Fail 'the package holds a library that must not be in it' }
Run-App (Join-Path $app 'splice-app.exe') @('--version') 'version'
$v = Get-Content (Join-Path $Out 'version.log.out')
if ($v -notmatch "^splice-app $([regex]::Escape($Version)) ") { Fail "splice-app --version says '$v'" }
Write-Host $v

Step '.splice file type'
$ext = Get-ItemProperty 'HKCU:\Software\Classes\.splice'
if ($ext.'(default)' -ne 'Splice.Project') { Fail ".splice is $($ext.'(default)')" }
$command = (Get-ItemProperty 'HKCU:\Software\Classes\Splice.Project\shell\open\command').'(default)'
$expected = (Quote (Join-Path $app 'splice-app.exe')) + ' "%1"'
if ($command -ne $expected) { Fail "Splice.Project opens with '$command'" }
Write-Host ".splice -> Splice.Project -> $command"

Step 'sample project: a title, converted to the native format and validated'
$splice = Join-Path $app 'splice.exe'
$titleJson = Join-Path $work 'title.splice.json'
Set-Content $titleJson -Encoding utf8NoBOM -Value @'
{"name": "smoke", "width": 640, "height": 360, "fps": 25, "media": [],
 "clips": [{"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 2, "in": 0,
            "title": "Splice", "titleStyle": {"fontSize": 12, "color": "#c6ed77"}}]}
'@
$title = Join-Path $work 'title.splice'
& $splice convert $titleJson $title; if ($LASTEXITCODE) { Fail 'splice convert' }
& $splice validate $title; if ($LASTEXITCODE) { Fail 'splice validate' }

Step 'export 1 s to ProRes and probe it'
$mov = Join-Path $work 'one-second.mov'
& $splice export $title $mov --codec prores_hq --range 0:1 --json | Set-Content (Join-Path $Out 'export.json')
if ($LASTEXITCODE) { Fail 'splice export' }
& $splice probe $mov | Set-Content (Join-Path $Out 'probe.json')
if ($LASTEXITCODE) { Fail 'splice probe' }
$report = Get-Content (Join-Path $Out 'export.json') -Raw | ConvertFrom-Json
$probe = (Get-Content (Join-Path $Out 'probe.json') -Raw | ConvertFrom-Json).video
if ($report.frames -ne 25 -or $probe.frame_count -ne 25 -or $probe.codec -ne 'prores' -or $probe.width -ne 640) {
    Fail "export: $($report | ConvertTo-Json -Compress) probe: $($probe | ConvertTo-Json -Compress)"
}
Write-Host "export ok: $($report.encode.encoder) $($probe.codec) $($probe.pix_fmt) $($probe.frame_count) frames"

Step 'editor: first frame on WARP'
$exe = Join-Path $app 'splice-app.exe'
Run-App $exe @('--no-recovery', '--size', '1280x800', '--screenshot', (Quote (Join-Path $Out 'first-frame.png')), '--screenshot-after', '20') 'first-frame'
if (!(Test-Path (Join-Path $Out 'first-frame.png'))) { Fail 'no first frame' }
$config = Join-Path $env:APPDATA 'Splice'
if (!(Test-Path $config)) { Fail "no settings folder at $config" }

Step 'open a project through the registered .splice command (the exported clip as media)'
$clipJson = Join-Path $work 'clip.splice.json'
$media = $mov.Replace('\', '/')
Set-Content $clipJson -Encoding utf8NoBOM -Value @"
{"name": "clip", "width": 640, "height": 360, "fps": 25,
 "media": [{"id": "m", "name": "one-second", "src": "$media", "type": "video", "duration": 1}],
 "clips": [{"id": "c", "mediaId": "m", "type": "video", "track": 1, "start": 0, "duration": 1, "in": 0}]}
"@
$projects = Join-Path ([Environment]::GetFolderPath('MyDocuments')) 'Splice smoke'
New-Item -ItemType Directory -Force $projects | Out-Null
$project = Join-Path $projects 'sample.splice'
& $splice convert $clipJson $project; if ($LASTEXITCODE) { Fail 'splice convert' }
# The registered command line with %1 filled in, as Explorer runs it on a double-click.
if ($command -notmatch '^"([^"]+)" "%1"$') { Fail "cannot read '$command'" }
Run-App $Matches[1] @((Quote $project), '--no-recovery', '--size', '1280x800', '--open-source', 'one-second',
    '--screenshot', (Quote (Join-Path $Out 'sample-project.png')), '--screenshot-after', '40') 'sample-project'
if (!(Test-Path (Join-Path $Out 'sample-project.png'))) { Fail 'no screenshot of the sample project' }
$recent = (Get-Content (Join-Path $config 'preferences.json') -Raw | ConvertFrom-Json).recent
if ($recent[0] -ne $project) { Fail "recent projects: $recent" }
Write-Host "opened and remembered: $($recent[0])"
Step 'resize stress: 20 window resizes while the program monitor plays (no wgpu validation error allowed)'
Run-App $exe @((Quote $project), '--no-recovery', '--config', (Quote (Join-Path $work 'stress-config')), '--size', '1280x800',
    '--resize-stress', '20') 'resize-stress'
$stress = Get-Content (Join-Path $Out 'resize-stress.log.out') | Select-String 'resize stress: (\d+) resizes, (\d+) program frames presented'
if (!$stress -or $stress.Matches[0].Groups[1].Value -ne '20' -or [int]$stress.Matches[0].Groups[2].Value -lt 1) {
    Fail "resize stress did not finish 20 resizes with program frames: $stress"
}
Write-Host $stress.Line

# A crash-recovery file stands in for one left by a crash: the uninstaller must keep it.
$recovery = Join-Path $config 'autosave\smoke-recovery.splice'
New-Item -ItemType Directory -Force (Split-Path $recovery) | Out-Null
Copy-Item $project $recovery

# --- Upgrading while Splice is running ---------------------------------------------------
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
$installedFiles = Hashes $app
function Start-Splice($name) {
    $p = Start-Process $exe -ArgumentList @((Quote $project), '--no-recovery', '--config', (Quote (Join-Path $work "running-$name")),
        '--size', '1024x700') -RedirectStandardError (Join-Path $Out "running-$name.log") -RedirectStandardOutput (Join-Path $Out "running-$name.out") -PassThru
    $null = $p.Handle
    Start-Sleep -Seconds 8
    if ($p.HasExited) { Get-Content (Join-Path $Out "running-$name.log"); Fail "Splice did not keep running ($name)" }
    $p
}
function Stop-Splice($p) {
    if ($p -and !$p.HasExited) { & taskkill.exe /T /F /PID $p.Id | Out-Null; $null = $p.WaitForExit(10000) }
}
# What an interrupted upgrade left: 'intact' (entry, version, every file byte for byte, and the
# programs run), 'partial' (files or the entry changed or missing) or 'blocked' as well when the
# next install refuses the folder.
function Installed-State {
    $key = Get-ItemProperty (Uninstall-Key 'HKCU') -ErrorAction SilentlyContinue
    $diff = if (Test-Path $app) { Compare-Object $installedFiles (Hashes $app) } else { @('folder missing') }
    $runs = $false
    if (Test-Path $splice) { & $splice --version | Out-Null; $runs = ($LASTEXITCODE -eq 0) }
    if ($key -and $key.DisplayVersion -eq $Version -and !$diff -and $runs) { return 'intact' }
    $why = @()
    if (!$key) { $why += 'no uninstall entry' } elseif ($key.DisplayVersion -ne $Version) { $why += "entry says $($key.DisplayVersion)" }
    if ($diff) { $why += "$(@($diff).Count) file differences, e.g. $((@($diff) | Select-Object -First 3 | ForEach-Object { ($_.InputObject -split ' ')[0] }) -join '; ')" }
    if (!$runs) { $why += 'splice.exe does not run' }
    return "partial ($($why -join ', '))"
}
function Assert-Intact($label) {
    $state = Installed-State
    Write-Host "$($label): installed version $state"
    if ($state -ne 'intact') { Fail "$label left the installed version $state" }
}
# Runs a (non-silent) Setup, clicks through to the Preparing to Install page and cancels there
# when it lists running applications, then confirms "Exit Setup". Returns the exit code.
function Cancel-AtClosePrompt($setupExe, $log) {
    $p = Start-Process $setupExe -ArgumentList @('/CURRENTUSER', '/TASKS=associate', "/LOG=$log") -PassThru
    $null = $p.Handle
    $root = [Windows.Automation.AutomationElement]::RootElement
    $buttons = New-Object Windows.Automation.PropertyCondition([Windows.Automation.AutomationElement]::ControlTypeProperty,
        [Windows.Automation.ControlType]::Button)
    function Top($pattern) {
        $root.FindAll([Windows.Automation.TreeScope]::Children, [Windows.Automation.Condition]::TrueCondition) |
            Where-Object { $_.Current.Name -like $pattern } | Select-Object -First 1
    }
    function Press($window, $regex) {
        foreach ($b in $window.FindAll([Windows.Automation.TreeScope]::Descendants, $buttons)) {
            if ($b.Current.Name -match $regex -and $b.Current.IsEnabled -and !$b.Current.IsOffscreen) {
                $b.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern).Invoke()
                return $b.Current.Name
            }
        }
        return $null
    }
    $deadline = (Get-Date).AddSeconds(240)
    $prompted = $false
    $seen = ''
    while (!$p.HasExited -and (Get-Date) -lt $deadline) {
        $exit = Top 'Exit Setup*'
        if ($exit) { $null = Press $exit '^Yes$'; Start-Sleep -Milliseconds 500; continue }
        $w = Top 'Setup - Splice*'
        if ($w) {
            $seen = ($w.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition) |
                    ForEach-Object { $_.Current.Name } | Where-Object { $_ }) -join ' | '
            # Cancel asks "Exit Setup?" in a dialog that UI Automation shows inside the wizard's
            # own tree, not as a top-level window: answer Yes there, then wait for Setup to exit.
            if ($prompted -and $seen -match 'Exit Setup\?') {
                $yes = Press $w '^Yes$'
                if ($yes) { Write-Host '  answered "Exit Setup?" with Yes' }
                Start-Sleep -Milliseconds 700
                continue
            }
            if ($seen -match 'are using files that need to be updated') {
                if (!$prompted) { Write-Host 'Setup lists Splice as running; cancelling at that prompt' }
                $prompted = $true
                $null = Press $w '^Cancel$'
            } elseif (!$prompted) {
                $clicked = Press $w '^(Next|Install)'
                if ($clicked) { Write-Host "  clicked $clicked" }
            }
        }
        Start-Sleep -Milliseconds 700
    }
    if (!$p.HasExited) {
        & taskkill.exe /T /F /PID $p.Id | Out-Null
        Fail "Setup did not exit after cancelling (last page: $seen)"
    }
    if (!$prompted) { Fail "Setup never showed the close-applications prompt (last page: $seen; exit $($p.ExitCode))" }
    return $p.ExitCode
}
function Restore-Installed {
    # Only after the report on the old installer: put the original version back, whatever state
    # that left (this is the test machine's own test folder).
    try { if (Test-Path (Uninstall-Key 'HKCU')) { Run-Uninstaller 'HKCU' $app } } catch { Write-Host "  (uninstalling what was left: $_)" }
    if (Test-Path $app) { Remove-Item -Recurse -Force $app }
    Run-Setup $Setup @('/CURRENTUSER', '/TASKS=associate') (Join-Path $Out 'reinstall.log')
    $script:installedFiles = Hashes $app
    Assert-Intact 'reinstalling the original version'
}

if ($PrefixSetup) {
    Step 'before the fix: what an upgrade attempt leaves when Splice is running (reported, not asserted)'
    $running = $null
    try {
        $running = Start-Splice 'prefix-silent'
        $code = Start-Bounded $PrefixSetup @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/NOCLOSEAPPLICATIONS', '/CURRENTUSER',
            '/TASKS=associate', "/LOG=$(Join-Path $Out 'prefix-silent.log')") 'the pre-fix installer (silent)'
        Stop-Splice $running
        $state = Installed-State
        # The same Setup run again, as a person would after closing Splice.
        $retry = Start-Bounded $NextSetup @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', '/TASKS=associate',
            "/LOG=$(Join-Path $Out 'prefix-silent-retry.log')") 'installing again with Splice closed'
        Write-Host "REPORT pre-fix, silent, Splice running and not closed: setup exit $code; installed version $state; installing again afterwards: exit $retry"
    } catch {
        Write-Host "REPORT pre-fix, silent, Splice running and not closed: could not complete: $_"
    } finally {
        Stop-Splice $running
        Restore-Installed
    }
    try {
        $running = Start-Splice 'prefix-cancel'
        $code = Cancel-AtClosePrompt $PrefixSetup (Join-Path $Out 'prefix-cancel.log')
        Stop-Splice $running
        $state = Installed-State
        Write-Host "REPORT pre-fix, cancelled at the close-applications prompt: setup exit $code; installed version $state"
    } catch {
        Write-Host "REPORT pre-fix, cancelled at the close-applications prompt: could not complete: $_"
    } finally {
        Stop-Splice $running
        Restore-Installed
    }
}

Step 'upgrade with Splice running, silent, told not to close it: refused, installed version untouched'
$running = Start-Splice 'silent'
$code = Start-Bounded $NextSetup @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/NOCLOSEAPPLICATIONS', '/CURRENTUSER',
    '/TASKS=associate', "/LOG=$(Join-Path $Out 'upgrade-running-silent.log')") 'the installer (Splice running, silent)'
Select-String -Path (Join-Path $Out 'upgrade-running-silent.log') -Pattern 'still running|Cancelled with Splice running|Removing the installed' |
    ForEach-Object { Write-Host $_.Line }
if ($code -eq 0) { Fail 'Setup reported success although Splice was running and not closed' }
if ($running.HasExited) { Fail 'Setup closed Splice although told not to' }
Stop-Splice $running
Assert-Intact "the refused silent upgrade (exit $code)"

Step 'upgrade with Splice running, cancelled at the close-applications prompt: installed version untouched'
$running = Start-Splice 'cancel'
$code = Cancel-AtClosePrompt $NextSetup (Join-Path $Out 'upgrade-running-cancel.log')
if ($code -eq 0) { Fail 'Setup reported success although it was cancelled' }
if ($running.HasExited) { Fail 'Splice was closed although Setup was cancelled' }
Stop-Splice $running
Assert-Intact "the cancelled upgrade (exit $code)"

Step "upgrade to $NextVersion in place, with Splice running (Setup closes it)"
$running = Start-Splice 'upgrade'
$upgradeLog = Join-Path $Out 'upgrade.log'
try {
    $code = Start-Bounded $NextSetup @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', '/TASKS=associate',
        "/LOG=$upgradeLog") 'the upgrade (Splice running)'
    if ($code -ne 0) {
        # Setup could not close Splice: it must then have changed nothing. Close it and upgrade.
        Get-Content $upgradeLog -Tail 15
        if (!$running.HasExited) { Write-Host 'Setup could not close the running Splice (Restart Manager)' }
        Stop-Splice $running
        Assert-Intact "the upgrade Setup could not finish (exit $code)"
        Write-Host 'upgrading again with Splice closed'
        Run-Setup $NextSetup @('/CURRENTUSER', '/TASKS=associate') $upgradeLog
    } elseif (!$running.HasExited) {
        Fail 'the upgrade finished while the old Splice was still running from the folder'
    } else {
        Write-Host 'Setup closed the running Splice and upgraded'
    }
} finally {
    Stop-Splice $running
    # The installer's own account of the folder check (key, location found, verdict).
    Select-String -Path $upgradeLog -Pattern 'Installed Splice:|Folder check:|Removing the installed version' | ForEach-Object { Write-Host $_.Line }
}
if (!(Select-String -Path $upgradeLog -Pattern 'is the installed Splice \(an upgrade\)' -Quiet)) {
    Fail 'the upgrade did not recognise the installed Splice'
}
$entry = Get-ItemProperty (Uninstall-Key 'HKCU')
if ($entry.DisplayVersion -ne $NextVersion) { Fail "after the upgrade Add/Remove Programs says $($entry.DisplayVersion)" }
$splices = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' |
        Where-Object { (Get-ItemProperty $_.PSPath).DisplayName -eq 'Splice' })
if ($splices.Count -ne 1) { Fail "$($splices.Count) Splice entries in Add/Remove Programs" }
if ($entry.InstallLocation.TrimEnd('\') -ne $app) { Fail "the upgrade went to $($entry.InstallLocation)" }
# Exactly one uninstaller, the new version's own.
$uninstallers = @(Get-ChildItem $app -Filter 'unins*' | Sort-Object Name | ForEach-Object Name)
Write-Host "uninstaller files after the upgrade: $($uninstallers -join ', ')"
if (($uninstallers -join ',') -ne 'unins000.dat,unins000.exe') { Fail "expected one uninstaller after the upgrade, found: $($uninstallers -join ', ')" }
& $splice --version; if ($LASTEXITCODE) { Fail 'splice --version after the upgrade' }
if (!(Select-String -Path (Join-Path $Out 'upgrade.log') -Pattern 'Removing the installed version first' -Quiet)) {
    Fail 'the upgrade did not remove the old version with its own uninstaller'
}

Step 'uninstall: programs, shortcut and file type go; settings, recovery files and projects stay'
Run-Uninstaller 'HKCU' $app
foreach ($gone in @($app, $lnk, 'HKCU:\Software\Classes\Splice.Project')) {
    if (Test-Path $gone) { Fail "$gone is still there after uninstalling" }
}
if ((Get-ItemProperty 'HKCU:\Software\Classes\.splice' -ErrorAction SilentlyContinue).'(default)' -eq 'Splice.Project') {
    Fail '.splice still opens with Splice'
}
foreach ($kept in @($project, (Join-Path $config 'preferences.json'), $recovery)) {
    if (!(Test-Path $kept)) { Fail "the uninstaller removed $kept" }
}
Write-Host "kept: $project, $config"

Step 'a folder that already has files is refused and left alone'
$busy = Join-Path $env:RUNNER_TEMP 'busy folder'
New-Item -ItemType Directory -Force (Join-Path $busy 'licenses') | Out-Null
Set-Content (Join-Path $busy 'licenses\README.txt') 'my own notes, not Splice''s'
Set-Content (Join-Path $busy 'notes.txt') 'mine'
Set-Content (Join-Path $busy 'avcodec-62.dll') 'not a DLL, but mine'
$before = Hashes $busy
$log = Join-Path $Out 'install-busy-folder.log'
$busyCode = Start-Bounded $Setup @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', (Quote "/DIR=$busy"), "/LOG=$log") 'the installer (folder with files)'
if ($busyCode -eq 0) { Fail "the installer installed into $busy, which already had files" }
if ($busyCode -ne 7) { Fail "the refused install exited with $busyCode, not 7 (PrepareToInstall)" }
if (Test-Path (Join-Path $busy 'splice-app.exe')) { Fail "files were installed into $busy" }
if (Compare-Object $before (Hashes $busy)) { Fail "the refused install changed $busy" }
if (Test-Path (Uninstall-Key 'HKCU')) { Fail 'a refused install registered an uninstaller' }
Select-String -Path $log -Pattern 'Installed Splice:|Folder check:' | ForEach-Object { Write-Host $_.Line }
if (!(Select-String -Path $log -Pattern 'is not the installed Splice' -Quiet)) { Fail 'the refusal did not come from the folder check' }
Write-Host "refused (exit $busyCode); $busy unchanged"

Step 'a new folder of the person''s choosing'
$custom = Join-Path $env:RUNNER_TEMP 'My Apps & Tools\Splice'
Run-Setup $Setup @('/CURRENTUSER', '/TASKS=associate', (Quote "/DIR=$custom")) (Join-Path $Out 'install-custom.log')
if (!(Test-Path (Join-Path $custom 'licenses\SPLICE-LICENSE.txt'))) { Fail "not installed in $custom" }
& (Join-Path $custom 'splice.exe') --version; if ($LASTEXITCODE) { Fail "splice --version from $custom" }
Run-Uninstaller 'HKCU' $custom
if (Test-Path $custom) { Fail "the uninstaller left $custom" }

Step 'all-users install (administrator) and uninstall'
Run-Setup $Setup @('/ALLUSERS', '/TASKS=associate') (Join-Path $Out 'install-all-users.log')
$machine = Join-Path $env:ProgramFiles 'Splice'
if (!(Test-Path (Join-Path $machine 'splice-app.exe'))) { Fail "not installed in $machine" }
if ((Get-ItemProperty 'HKLM:\Software\Classes\.splice').'(default)' -ne 'Splice.Project') { Fail 'no machine-wide .splice' }
& (Join-Path $machine 'splice.exe') --version; if ($LASTEXITCODE) { Fail 'splice --version (all users)' }
Run-Uninstaller 'HKLM' $machine
if (Test-Path (Join-Path $machine 'splice-app.exe')) { Fail 'the all-users uninstall left the programs' }
Write-Host ''
Write-Host "smoke: all checks passed (Splice $Version -> $NextVersion)"
