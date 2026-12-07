# Signs the staged programs and builds the signed installer (and its signed uninstaller). The
# release workflow runs this in the only step that receives the signing secrets.
#
#   SIGN_PFX (base64 PFX), SIGN_PASSWORD, SIGN_TIMESTAMP in the environment;
#   pwsh native/packaging/windows/sign-and-build.ps1 -Stage DIR -Out DIR -Iscc ISCC.exe -Iss splice.iss -Version 0.2.0-alpha.1
#
# The certificate goes into the user's certificate store (not exportable) and the PFX file is
# deleted at once, so signtool is given a thumbprint rather than a file and a password on its
# command line; the certificate and its key are removed before the script returns, before any
# packaged program runs.
param(
    [Parameter(Mandatory)] [string] $Stage,
    [Parameter(Mandatory)] [string] $Out,
    [Parameter(Mandatory)] [string] $Iscc,
    [Parameter(Mandatory)] [string] $Iss,
    [Parameter(Mandatory)] [string] $Version
)
$ErrorActionPreference = 'Stop'
if (!$env:SIGN_PFX -or !$env:SIGN_PASSWORD -or !$env:SIGN_TIMESTAMP) { throw 'SIGN_PFX, SIGN_PASSWORD and SIGN_TIMESTAMP are required' }
$signtool = (Get-ChildItem 'C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe' | Sort-Object FullName | Select-Object -Last 1).FullName
if (!$signtool) { throw 'signtool.exe not found' }
$pfx = Join-Path $env:RUNNER_TEMP ("sign-" + [guid]::NewGuid() + '.pfx')
$cert = $null
try {
    [IO.File]::WriteAllBytes($pfx, [Convert]::FromBase64String($env:SIGN_PFX))
    $password = ConvertTo-SecureString $env:SIGN_PASSWORD -AsPlainText -Force
    $cert = Import-PfxCertificate -FilePath $pfx -CertStoreLocation Cert:\CurrentUser\My -Password $password
    Remove-Item $pfx -Force
    $thumb = $cert.Thumbprint
    $sign = @('sign', '/sha1', $thumb, '/s', 'My', '/fd', 'sha256', '/tr', $env:SIGN_TIMESTAMP, '/td', 'sha256')
    # Splice's programs only; FFmpeg's DLLs stay exactly as built (their source is in licenses\).
    $programs = Get-ChildItem $Stage -Filter '*.exe' -File
    foreach ($exe in $programs) {
        & $signtool @sign $exe.FullName
        if ($LASTEXITCODE) { throw "signtool failed on $($exe.Name)" }
    }
    $tool = "`"$signtool`" sign /sha1 $thumb /s My /fd sha256 /tr $env:SIGN_TIMESTAMP /td sha256 `$f"
    & $Iscc /Q "/DAppVersion=$Version" "/DStage=$Stage" "/DOutDir=$Out" /DSign "/Ssplicesign=$tool" $Iss
    if ($LASTEXITCODE) { throw "iscc failed ($LASTEXITCODE)" }
    foreach ($f in @($programs.FullName) + @((Get-ChildItem $Out -Filter '*.exe').FullName)) {
        $s = Get-AuthenticodeSignature $f
        if ($s.Status -ne 'Valid') { throw "$f is not validly signed: $($s.Status) $($s.StatusMessage)" }
        Write-Host "signed: $(Split-Path $f -Leaf) ($($s.SignerCertificate.Subject))"
    }
} finally {
    if (Test-Path $pfx) { Remove-Item $pfx -Force }
    if ($cert) { Remove-Item "Cert:\CurrentUser\My\$($cert.Thumbprint)" -DeleteKey }
}
