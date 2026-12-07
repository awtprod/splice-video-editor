# Installs the Windows installer silently and uses Splice the way a person would, on WARP (the
# software Direct3D 12 adapter), with no sound card:
#
#   per-user install (no administrator) -> files, Start menu, uninstall entry, .splice file type
#   -> sample project converted and validated -> 1 s ProRes export probed -> editor's first
#   frame -> the sample opened through the registered .splice command, the exported clip decoded
#   in the source monitor -> upgrade to a newer version in place -> uninstall, with settings,
#   recovery files and projects still there -> all-users install and uninstall.
#
#   pwsh native/packaging/windows/smoke.ps1 -Setup Splice-0.1.0-windows-x64-setup.exe `
#       -NextSetup Splice-0.1.1-windows-x64-setup.exe -Version 0.1.0 -NextVersion 0.1.1 -Out DIR
param(
    [Parameter(Mandatory)] [string] $Setup,
    [Parameter(Mandatory)] [string] $NextSetup,
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $NextVersion,
    [Parameter(Mandatory)] [string] $Out
)
$ErrorActionPreference = 'Stop'
$AppId = '{6C1E3F0A-5B2D-4C7E-9A41-2F8D3B6E7C15}_is1'
$env:SPLICE_GPU = 'software'
$env:WGPU_BACKEND = 'dx12'
$env:SPLICE_AUDIO_DEVICE = 'null'
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$work = Join-Path $env:RUNNER_TEMP 'splice-smoke'
New-Item -ItemType Directory -Force $work | Out-Null

function Step($text) { Write-Host ''; Write-Host "== $text" }
function Fail($text) { throw "smoke: FAILED: $text" }
function Run-Setup($exe, [string[]] $extra, $log) {
    $argList = @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=$log") + $extra
    $p = Start-Process $exe -ArgumentList $argList -Wait -PassThru
    if ($p.ExitCode) { Get-Content $log -Tail 30; Fail "$exe exited with $($p.ExitCode)" }
}
function Uninstall-Key($root) { "${root}:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$AppId" }
function Run-Uninstaller($root, $app) {
    $key = Get-ItemProperty (Uninstall-Key $root)
    $exe = $key.UninstallString.Trim('"')
    $p = Start-Process $exe -ArgumentList '/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART' -Wait -PassThru
    if ($p.ExitCode) { Fail "the uninstaller exited with $($p.ExitCode)" }
    # The uninstaller continues from a copy in %TEMP%: wait for it to finish.
    $deadline = (Get-Date).AddSeconds(120)
    while ((Test-Path (Uninstall-Key $root)) -or (Test-Path (Join-Path $app 'splice-app.exe'))) {
        if ((Get-Date) -gt $deadline) { Fail 'the uninstaller did not finish in 120 s' }
        Start-Sleep -Milliseconds 500
    }
}
function Run-App($exe, [string[]] $arguments, $name) {
    $err = Join-Path $Out "$name.log"
    $p = Start-Process $exe -ArgumentList $arguments -RedirectStandardError $err -RedirectStandardOutput "$err.out" -PassThru
    $null = $p.Handle # keeps the exit code readable after the process ends
    if (!$p.WaitForExit(180000)) { $p.Kill(); Get-Content $err; Fail "$name did not finish in 180 s" }
    Get-Content $err
    if ($p.ExitCode) { Fail "$name exited with $($p.ExitCode)" }
}
function Quote($s) { '"' + $s + '"' }

Step "per-user install of $(Split-Path $Setup -Leaf)"
Run-Setup $Setup @('/CURRENTUSER', '/TASKS=associate') (Join-Path $Out 'install.log')
$app = Join-Path $env:LOCALAPPDATA 'Programs\Splice'
$files = @('splice-app.exe', 'splice.exe', 'splice-audio.exe', 'splice-aaf.exe', 'splice-interchange.exe',
    'splice-nleprojects.exe', 'splice-player.exe', 'splice.ico', 'README.txt', 'licenses\README.txt',
    'licenses\SPLICE-LICENSE.txt', 'licenses\THIRD-PARTY-RUST.txt', 'licenses\ffmpeg\COPYING.LGPLv2.1',
    'licenses\ffmpeg\REPLACING-FFMPEG.txt', 'licenses\fonts\egui-OFL.txt', 'licenses\fonts\egui-UFL.txt')
foreach ($f in $files) { if (!(Test-Path (Join-Path $app $f))) { Fail "$f was not installed" } }
foreach ($lib in 'avcodec', 'avformat', 'avutil', 'swresample', 'swscale') {
    if (@(Get-ChildItem $app -Filter "$lib-*.dll").Count -ne 1) { Fail "expected one $lib DLL beside the programs" }
}
if (!(Get-ChildItem (Join-Path $app 'licenses\ffmpeg\source') -Filter 'ffmpeg-*.tar.xz')) { Fail 'FFmpeg source missing' }
$lnk = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Splice.lnk'
if (!(Test-Path $lnk)) { Fail 'no Start menu shortcut' }
$target = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk).TargetPath
if ($target -ne (Join-Path $app 'splice-app.exe')) { Fail "the shortcut points at $target" }
$entry = Get-ItemProperty (Uninstall-Key 'HKCU')
if ($entry.DisplayVersion -ne $Version) { Fail "Add/Remove Programs says $($entry.DisplayVersion)" }
Write-Host "installed $($entry.DisplayName) $($entry.DisplayVersion) in $app (per user)"
& (Join-Path $app 'splice.exe') --version
if ($LASTEXITCODE) { Fail 'splice --version' }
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
# A crash-recovery file stands in for one left by a crash: the uninstaller must keep it.
$recovery = Join-Path $config 'autosave\smoke-recovery.splice'
New-Item -ItemType Directory -Force (Split-Path $recovery) | Out-Null
Copy-Item $project $recovery

Step "upgrade to $NextVersion in place"
Run-Setup $NextSetup @('/CURRENTUSER', '/TASKS=associate') (Join-Path $Out 'upgrade.log')
$entry = Get-ItemProperty (Uninstall-Key 'HKCU')
if ($entry.DisplayVersion -ne $NextVersion) { Fail "after the upgrade Add/Remove Programs says $($entry.DisplayVersion)" }
$splices = @(Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall' |
        Where-Object { (Get-ItemProperty $_.PSPath).DisplayName -eq 'Splice' })
if ($splices.Count -ne 1) { Fail "$($splices.Count) Splice entries in Add/Remove Programs" }
if ($entry.InstallLocation.TrimEnd('\') -ne $app) { Fail "the upgrade went to $($entry.InstallLocation)" }
& $splice --version; if ($LASTEXITCODE) { Fail 'splice --version after the upgrade' }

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
