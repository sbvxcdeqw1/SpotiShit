param(
    [string]$Version,
    [string]$BundleRoot = (Join-Path $PSScriptRoot '..\..'),
    [string]$WixPath
)

$ErrorActionPreference = 'Stop'
$sourceRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$BundleRoot = (Resolve-Path -LiteralPath $BundleRoot).Path
if (-not $Version) {
    $manifest = [IO.File]::ReadAllText((Join-Path $sourceRoot 'psst-gui\Cargo.toml'))
    $Version = [regex]::Match($manifest, '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value
    if (-not $Version) { throw 'Set the SpotiShit MSI version.' }
}
$player = Join-Path $BundleRoot 'SpotiShit.exe'
$compiledVersion = [Diagnostics.FileVersionInfo]::GetVersionInfo($player).ProductVersion
if ($compiledVersion -ne $Version) {
    throw "SpotiShit.exe is version $compiledVersion but the MSI is version $Version."
}
$tools = Join-Path $BundleRoot 'psst-build-tools'
if (-not $WixPath) { $WixPath = Join-Path $tools 'wix314' }

$artifacts = Join-Path $sourceRoot 'target\release\build'
$icon = Get-ChildItem -LiteralPath (Join-Path $artifacts 'psst-gui') -Recurse -Filter 'psst.ico' |
    Sort-Object LastWriteTime -Descending | Select-Object -First 1
if (-not $icon) { throw 'Build the Windows release to generate the SpotiShit icon.' }

$build = Join-Path $tools ('installer-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $build -Force | Out-Null
$setup = Join-Path $build 'Setup-Soloist.ps1'
$license = Join-Path $build 'license.rtf'
$object = Join-Path $build 'SpotiShit.wixobj'
$package = Join-Path $build 'SpotiShit-Setup-x64.msi'

try {
    $scriptText = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'Setup-Soloist.ps1'))
    [IO.File]::WriteAllText($setup, $scriptText, [Text.UTF8Encoding]::new($true))
    $licenseText = [IO.File]::ReadAllText((Join-Path $sourceRoot 'LICENSE.md'))
    $escaped = $licenseText.Replace('\', '\\').Replace('{', '\{').Replace('}', '\}')
    $rtf = '{\rtf1\ansi\deff0{\fonttbl{\f0 Segoe UI;}}\f0\fs20 ' +
        ($escaped -replace '\r?\n', '\par ') + '}'
    [IO.File]::WriteAllText($license, $rtf, [Text.Encoding]::ASCII)

    $compileArgs = @('-nologo', '-arch', 'x64', "-dVersion=$Version", "-dBundleRoot=$BundleRoot",
        "-dSourceRoot=$sourceRoot",
        "-dIconPath=$($icon.FullName)", "-dLicenseRtf=$license", "-dSoloistSetupPath=$setup",
        '-out', $object, (Join-Path $PSScriptRoot 'SpotiShit.wxs'))
    & (Join-Path $WixPath 'candle.exe') @compileArgs
    if ($LASTEXITCODE -ne 0) { throw "WiX candle failed with code $LASTEXITCODE." }

    & (Join-Path $WixPath 'light.exe') -nologo -ext WixUIExtension -ext WixUtilExtension -cultures:ru-ru -out $package $object
    if ($LASTEXITCODE -ne 0) { throw "WiX light failed with code $LASTEXITCODE." }

    $destination = Join-Path $BundleRoot 'SpotiShit-Setup-x64.msi'
    Copy-Item -LiteralPath $package -Destination $destination -Force
    Get-Item -LiteralPath $destination | Select-Object FullName, Length, LastWriteTime
} finally {
    Get-ChildItem -LiteralPath $build -File | Remove-Item
    Remove-Item -LiteralPath $build
}
