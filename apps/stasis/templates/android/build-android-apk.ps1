[CmdletBinding()]
param(
    # Stasis CLI to use; defaults to `stasis` on PATH.
    [string]$StasisPath = "",
    # Gradle launcher; defaults to `gradle` on PATH.
    [string]$GradlePath = "",
    # Install the APK on the single connected device or emulator after building.
    [switch]$Install
)

# Builds an installable debug APK for this project. Gradle signs debug builds
# with the standard Android debug keystore, so the APK installs with adb.
# Requires ANDROID_HOME (or ANDROID_SDK_ROOT) with the NDK and build tools.
# Released toolchains package a prebuilt runtime; a source-built development
# toolchain also needs STASIS_SDL3_SOURCE and STASIS_SDL3_IMAGE_SOURCE set.
$ErrorActionPreference = "Stop"
$projectRoot = Split-Path -Parent $PSScriptRoot
$manifest = Get-Content -LiteralPath (Join-Path $projectRoot "stasis.json") -Raw | ConvertFrom-Json
$name = [string]$manifest.name
if (-not $name) { throw "stasis.json has no project name" }
$version = if ($manifest.android -and $manifest.android.version_name) { [string]$manifest.android.version_name } else { "1.0.0" }
$fileName = ($name.ToLowerInvariant() -replace '[^a-z0-9]+', '-').Trim('-')
if (-not $fileName) { $fileName = "app" }

$stasis = if ($StasisPath) { [IO.Path]::GetFullPath($StasisPath) } else { (Get-Command stasis).Source }
$gradle = if ($GradlePath) { [IO.Path]::GetFullPath($GradlePath) } else { (Get-Command gradle).Source }
if (-not ($env:ANDROID_HOME -or $env:ANDROID_SDK_ROOT)) { throw "ANDROID_HOME or ANDROID_SDK_ROOT is required" }

$packageOutput = Join-Path $projectRoot "dist/android"
if (Test-Path -LiteralPath $packageOutput) { Remove-Item -LiteralPath $packageOutput -Recurse -Force }
Push-Location $projectRoot
try {
    & $stasis package --target android-arm64 --out $packageOutput
    if ($LASTEXITCODE -ne 0) { throw "stasis package failed with exit code $LASTEXITCODE" }
    & $gradle -p (Join-Path $packageOutput "android") ':app:assembleDebug' '--no-daemon' '--console=plain'
    if ($LASTEXITCODE -ne 0) { throw "Gradle failed with exit code $LASTEXITCODE" }
} finally { Pop-Location }

$builtApk = Join-Path $packageOutput "android/app/build/outputs/apk/debug/app-debug.apk"
if (-not (Test-Path -LiteralPath $builtApk -PathType Leaf)) { throw "Gradle did not produce $builtApk" }
$artifact = Join-Path $projectRoot "dist/$fileName-$version-android-arm64-debug.apk"
Copy-Item -LiteralPath $builtApk -Destination $artifact -Force
Write-Output "APK: $artifact"

if ($Install) {
    $sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { $env:ANDROID_SDK_ROOT }
    & (Join-Path $sdk "platform-tools/adb") install -r $artifact
    if ($LASTEXITCODE -ne 0) { throw "adb install failed with exit code $LASTEXITCODE" }
}
