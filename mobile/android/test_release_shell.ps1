param(
    [string]$Serial = $env:ANDROID_SERIAL,
    [string]$OutputPath = "",
    [string]$ProjectPath = "samples/android_aot_seam",
    [string]$ExpectationsPath = "",
    [string]$RequiredScalarBindingSymbol = "",
    [int]$MinimumScalarBindingOrdinal = 0,
    [ValidateSet("android-arm64", "android-x86_64")]
    [string]$Target = "android-arm64",
    [int]$TotalTimeoutSeconds = 900
)

$ErrorActionPreference = "Stop"
$startedAt = [System.Diagnostics.Stopwatch]::StartNew()
$scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Split-Path -Parent (Split-Path -Parent $scriptRoot)
$runningOnWindows = [System.IO.Path]::DirectorySeparatorChar -eq [char]'\'
$executableSuffix = if ($runningOnWindows) { ".exe" } else { "" }
$androidHome = if ($env:ANDROID_HOME) {
    $env:ANDROID_HOME
} elseif ($env:ANDROID_SDK_ROOT) {
    $env:ANDROID_SDK_ROOT
} elseif (-not $runningOnWindows) {
    Join-Path ([Environment]::GetFolderPath("UserProfile")) "Library/Android/sdk"
} else {
    "C:\Android\Sdk"
}
$adb = Join-Path (Join-Path $androidHome "platform-tools") "adb$executableSuffix"
if (-not (Test-Path $adb)) { throw "adb was not found: $adb" }
if (-not $Serial) { throw "Pass -Serial or set ANDROID_SERIAL to one Android target" }
$requiredAbi = if ($Target -eq "android-x86_64") { "x86_64" } else { "arm64-v8a" }
$projectRoot = if ([System.IO.Path]::IsPathRooted($ProjectPath)) {
    [System.IO.Path]::GetFullPath($ProjectPath)
} else {
    [System.IO.Path]::GetFullPath((Join-Path $repoRoot $ProjectPath))
}
if (-not (Test-Path (Join-Path $projectRoot "stasis.json"))) {
    throw "Android seam project is missing stasis.json: $projectRoot"
}
if (-not $ExpectationsPath) {
    $ExpectationsPath = Join-Path $projectRoot "android_seam_expectations.json"
} elseif (-not [System.IO.Path]::IsPathRooted($ExpectationsPath)) {
    $ExpectationsPath = Join-Path $repoRoot $ExpectationsPath
}
$ExpectationsPath = [System.IO.Path]::GetFullPath($ExpectationsPath)
if (-not (Test-Path $ExpectationsPath)) {
    throw "Android seam expectations are missing: $ExpectationsPath"
}
$testId = (Get-Content -Raw $ExpectationsPath | ConvertFrom-Json).test_id
if (-not $testId) { throw "Android seam expectations do not name test_id" }

$stamp = (Get-Date).ToUniversalTime().ToString("yyyyMMddTHHmmssZ")
$sourceCommit = $env:STASIS_SOURCE_COMMIT
if (-not $sourceCommit) {
    $sourceCommit = (& git rev-parse HEAD).Trim()
    if ($LASTEXITCODE -ne 0 -or -not $sourceCommit) {
        throw "Unable to resolve the source commit for $testId"
    }
}
$releaseId = $env:STASIS_RELEASE_ID
if (-not $releaseId) { $releaseId = "android-seam-$testId-$stamp" }
$buildFingerprint = (& python tools/compute_toolchain_fingerprint.py `
    --source-commit $sourceCommit --release-id $releaseId).Trim()
if ($LASTEXITCODE -ne 0 -or $buildFingerprint -notmatch '^[0-9a-f]{64}$') {
    throw "Unable to compute the verified toolchain fingerprint for $testId"
}
$env:STASIS_SOURCE_COMMIT = $sourceCommit
$env:STASIS_RELEASE_ID = $releaseId
$env:STASIS_BUILD_FINGERPRINT = $buildFingerprint
if (-not $OutputPath) {
    $OutputPath = Join-Path $repoRoot "target\$($testId.ToLowerInvariant().Replace('-', ''))\$stamp"
}
$artifactRoot = [System.IO.Path]::GetFullPath($OutputPath)
$workspaceRoot = Join-Path $artifactRoot "w"
$packageRoot = Join-Path $workspaceRoot "d"
$evidenceRoot = Join-Path $artifactRoot "e"
New-Item -ItemType Directory -Force -Path $artifactRoot | Out-Null
New-Item -ItemType Directory -Force -Path $evidenceRoot | Out-Null
Copy-Item -LiteralPath $projectRoot -Destination $workspaceRoot -Recurse
if (-not $env:STASIS_CLI_EXECUTABLE) {
    $vendorRoot = [System.IO.Path]::Combine($workspaceRoot, "vendor", "stasis", "src")
    New-Item -ItemType Directory -Force -Path $vendorRoot | Out-Null
    Copy-Item -LiteralPath (Join-Path $repoRoot "src\stdlib") `
        -Destination (Join-Path $vendorRoot "stdlib") -Recurse
}

function Assert-In-Time([string]$Step) {
    if ($startedAt.Elapsed.TotalSeconds -gt $TotalTimeoutSeconds) {
        throw "Android release-shell seam exceeded ${TotalTimeoutSeconds}s after $Step"
    }
}

function Resolve-Gradle {
    $gradleName = if ($runningOnWindows) { "gradle.bat" } else { "gradle" }
    if ($runningOnWindows -and $env:ChocolateyInstall) {
        $installed = Get-ChildItem (Join-Path $env:ChocolateyInstall "lib\gradle\tools") `
            -Recurse -Filter gradle.bat -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1
        if ($installed) { return $installed.FullName }
    }
    $command = Get-Command $gradleName -CommandType Application -All -ErrorAction SilentlyContinue |
        Where-Object { [System.IO.Path]::GetFileName($_.Source) -eq $gradleName } |
        Select-Object -First 1
    if ($command) { return $command.Source }
    throw "$gradleName was not found; install Gradle 8.9 or newer"
}

$gradleInitArgs = @()
if ($env:STASIS_GRADLE_INIT_SCRIPT) {
    if (-not (Test-Path -LiteralPath $env:STASIS_GRADLE_INIT_SCRIPT -PathType Leaf) -or
            -not $env:STASIS_ANDROID_TEST_KEYSTORE_PATH -or
            -not (Test-Path -LiteralPath $env:STASIS_ANDROID_TEST_KEYSTORE_PATH -PathType Leaf) -or
            -not $env:STASIS_ANDROID_TEST_STORE_PASSWORD -or
            -not $env:STASIS_ANDROID_TEST_KEY_PASSWORD -or
            -not $env:STASIS_EXPECTED_ANDROID_TEST_SIGNER_SHA256) {
        throw "Staged Android test signing inputs are incomplete"
    }
    $gradleInitArgs = @("--init-script", $env:STASIS_GRADLE_INIT_SCRIPT)
} elseif ($env:STASIS_EXPECTED_ANDROID_TEST_SIGNER_SHA256) {
    throw "An expected Android test signer was configured without its Gradle init script"
}

function Assert-AndroidTestSigner([string]$Apk, [string]$EvidencePath) {
    if (-not $env:STASIS_EXPECTED_ANDROID_TEST_SIGNER_SHA256) { return }
    $apksigner = Join-Path $androidHome "build-tools/35.0.0/apksigner"
    if (-not $runningOnWindows -and -not (Test-Path -LiteralPath $apksigner -PathType Leaf)) {
        throw "Android SDK apksigner was not found: $apksigner"
    }
    if ($runningOnWindows) {
        $apksigner = Join-Path $androidHome "build-tools/35.0.0/apksigner.bat"
    }
    $output = @(& $apksigner verify --verbose --print-certs $Apk 2>&1)
    if ($LASTEXITCODE -ne 0) { throw "Android test APK signature verification failed" }
    $match = [regex]::Match(($output -join "`n"), '(?im)^\s*Signer #1 certificate SHA-256 digest:\s*([0-9a-f: ]+)\s*$')
    if (-not $match.Success) { throw "Android test APK omitted its signer certificate digest" }
    $actual = ($match.Groups[1].Value -replace '[:\s]', '').ToLowerInvariant()
    $expected = ($env:STASIS_EXPECTED_ANDROID_TEST_SIGNER_SHA256 -replace '[:\s]', '').ToLowerInvariant()
    if ($actual -ne $expected) { throw "Android test APK signer differs from the documented test certificate" }
    $apkHash = (Get-FileHash -LiteralPath $Apk -Algorithm SHA256).Hash.ToLowerInvariant()
    $receipt = @{
        schema = "stasis.android_test_signer.v1"
        artifact = [System.IO.Path]::GetFileName($Apk)
        apk_sha256 = $apkHash
        signer_sha256 = $actual
        expected_signer_sha256 = $expected
        result = "passed"
    } | ConvertTo-Json -Depth 4
    Set-Content -LiteralPath $EvidencePath -Value $receipt -Encoding utf8
    Write-Output "Verified Android test signer SHA-256 $actual"
}

$abiOutput = @(& $adb -s $Serial shell getprop ro.product.cpu.abi)
if ($LASTEXITCODE -ne 0 -or $abiOutput.Count -eq 0) {
    throw "Unable to inspect Android device $Serial"
}
$abi = ($abiOutput -join "").Trim()
$abiList = (& $adb -s $Serial shell getprop ro.product.cpu.abilist).Trim() -split ','
if ($LASTEXITCODE -ne 0 -or $requiredAbi -notin $abiList) {
    throw "$testId requires $requiredAbi support; $Serial reports '$abi' ($($abiList -join ','))"
}
if (-not $env:STASIS_SDL3_SOURCE -or -not $env:STASIS_SDL3_IMAGE_SOURCE) {
    throw "Set STASIS_SDL3_SOURCE and STASIS_SDL3_IMAGE_SOURCE to the pinned source trees"
}

Push-Location $repoRoot
try {
    $isStagedArchive = -not [string]::IsNullOrWhiteSpace($env:STASIS_CLI_EXECUTABLE)
    if ($isStagedArchive) {
        $compiler = [System.IO.Path]::GetFullPath($env:STASIS_CLI_EXECUTABLE)
        if (-not (Test-Path -LiteralPath $compiler -PathType Leaf)) {
            throw "Configured staged archive compiler is missing: $compiler"
        }
        if (-not $env:STASIS_RUNTIME_LIBRARY_PATH -or
                -not (Test-Path -LiteralPath $env:STASIS_RUNTIME_LIBRARY_PATH -PathType Leaf)) {
            throw "Staged archive mode requires its matching STASIS_RUNTIME_LIBRARY_PATH"
        }
        & $compiler --workspace $workspaceRoot package-mobile `
            --target $Target --out d --development-build
    } else {
        python tools/cargo_cache.py run -- cargo build -p stasis
        if ($LASTEXITCODE -ne 0) { throw "$testId compiler build failed with exit code $LASTEXITCODE" }
        $commonGit = (& git rev-parse --path-format=absolute --git-common-dir).Trim()
        if ($LASTEXITCODE -ne 0) { throw "Unable to resolve the shared Cargo target" }
        $compiler = [System.IO.Path]::Combine(
            (Split-Path -Parent $commonGit),
            "build",
            "codex-cargo-target",
            "debug",
            "stasis$executableSuffix"
        )
        if (-not (Test-Path $compiler)) { throw "Built Stasis compiler is missing: $compiler" }
        & $compiler --workspace $workspaceRoot package-mobile `
            --target $Target --out d --development-build
    }
    if ($LASTEXITCODE -ne 0) { throw "$testId package-mobile failed with exit code $LASTEXITCODE" }
    Assert-In-Time "package-mobile"

    if ($RequiredScalarBindingSymbol) {
        $publishedBindings = Join-Path $packageRoot "aot/published_aot_bindings.c"
        if (-not (Test-Path $publishedBindings)) {
            throw "$testId generated AOT bindings are missing: $publishedBindings"
        }
        $scalarBindings = @(Select-String -Path $publishedBindings `
            -Pattern 'stasis_jit_register_global_(i32|f32|f64)_ptr\(')
        if ($scalarBindings.Count -lt $MinimumScalarBindingOrdinal) {
            throw "$testId generated only $($scalarBindings.Count) scalar bindings; expected at least $MinimumScalarBindingOrdinal"
        }
        # A struct field lives inside its instance's state block, so its binding
        # registers the block address plus the field's offset. The generated file
        # names that location once, in a #define for the field's symbol.
        $bindingTarget = $RequiredScalarBindingSymbol
        $blockDefine = @(Select-String -Path $publishedBindings -SimpleMatch `
            -Pattern "#define $RequiredScalarBindingSymbol ")
        if ($blockDefine.Count -eq 1 -and
            $blockDefine[0].Line -match '\((stasis_state_block_[0-9a-f_]+ \+ \d+)\)\)\s*$') {
            $bindingTarget = "($($Matches[1]))"
        }
        $targetBindings = @($scalarBindings | Where-Object {
            $_.Line.Contains($bindingTarget)
        })
        if ($targetBindings.Count -ne 1) {
            throw "$testId expected one scalar binding for '$RequiredScalarBindingSymbol', found $($targetBindings.Count)"
        }
        $targetOrdinal = [Array]::IndexOf($scalarBindings, $targetBindings[0]) + 1
        if ($targetOrdinal -lt $MinimumScalarBindingOrdinal) {
            throw "$testId scalar binding '$RequiredScalarBindingSymbol' was ordinal $targetOrdinal; expected at least $MinimumScalarBindingOrdinal"
        }
        Write-Output "$testId generated $($scalarBindings.Count) scalar bindings; '$RequiredScalarBindingSymbol' is ordinal $targetOrdinal"
    }

    $gradle = Resolve-Gradle
    if ($testId -ne "IT-022") {
        & $gradle @gradleInitArgs -p (Join-Path $packageRoot "android") `
            :app:assembleDebug -PstasisSeamTests=true --no-daemon --max-workers=2 --console=plain
        if ($LASTEXITCODE -ne 0) { throw "$testId Gradle build failed with exit code $LASTEXITCODE" }
        Assert-In-Time "Gradle build"
    }

    $apk = [System.IO.Path]::Combine(
        $packageRoot,
        "android",
        "app",
        "build",
        "outputs",
        "apk",
        "debug",
        "app-debug.apk"
    )
    if ($testId -ne "IT-022" -and -not (Test-Path $apk)) {
        throw "Generated Android APK is missing: $apk"
    }
    if ($testId -ne "IT-022") {
        Assert-AndroidTestSigner $apk (Join-Path $evidenceRoot "android-test-signer.json")
    }
    $packageManifest = Join-Path $packageRoot "stasis_mobile_package.json"
    if ($testId -eq "IT-022") {
        $variants = @("missing", "tampered", "traversal", "duplicate", "oversized", "malformed-manifest")
        foreach ($variant in $variants) {
            Assert-In-Time "IT-022 $variant setup"
            $variantRoot = Join-Path $artifactRoot (Join-Path "variants" $variant)
            Copy-Item -LiteralPath $packageRoot -Destination $variantRoot -Recurse
            $variantExpectations = Join-Path $variantRoot "android_seam_expectations.json"
            Copy-Item -LiteralPath $ExpectationsPath -Destination $variantExpectations
            python tools/ci/mutate_android_asset_variant.py `
                --root (Join-Path $variantRoot "android/app/src/main/assets/stasis_game") `
                --variant $variant `
                --expectations $variantExpectations
            if ($LASTEXITCODE -ne 0) { throw "IT-022 $variant mutation failed" }
            & $gradle @gradleInitArgs -p (Join-Path $variantRoot "android") `
                :app:assembleDebug -PstasisSeamTests=true --no-daemon --max-workers=2 --console=plain
            if ($LASTEXITCODE -ne 0) { throw "IT-022 $variant Gradle build failed with exit code $LASTEXITCODE" }
            $variantApk = Join-Path $variantRoot "android/app/build/outputs/apk/debug/app-debug.apk"
            Assert-AndroidTestSigner $variantApk (Join-Path $evidenceRoot "$variant-android-test-signer.json")
            $retentionArgs = @()
            if ($variant -eq $variants[-1]) { $retentionArgs = @("--retain-installed-package") }
            python tools/ci/run_android_release_shell_seam.py `
                --adb $adb `
                --serial $Serial `
                --apk $variantApk `
                --package-manifest (Join-Path $variantRoot "stasis_mobile_package.json") `
                --expectations $variantExpectations `
                --output (Join-Path $evidenceRoot $variant) `
                --asset-variant $variant `
                @retentionArgs `
                --timeout-seconds ([math]::Max(15, $TotalTimeoutSeconds - [math]::Floor($startedAt.Elapsed.TotalSeconds)))
            if ($LASTEXITCODE -ne 0) { throw "IT-022 $variant device acceptance failed with exit code $LASTEXITCODE" }
        }
        # The pristine build is the recovery proof after all rejected packages.
        & $gradle @gradleInitArgs -p (Join-Path $packageRoot "android") `
            :app:assembleDebug -PstasisSeamTests=true --no-daemon --max-workers=2 --console=plain
        if ($LASTEXITCODE -ne 0) { throw "IT-022 valid recovery Gradle build failed with exit code $LASTEXITCODE" }
        if (-not (Test-Path $apk)) { throw "Generated Android APK is missing: $apk" }
        Assert-AndroidTestSigner $apk (Join-Path $evidenceRoot "valid-recovery-android-test-signer.json")
        Assert-In-Time "IT-022 valid recovery build"
        $validExpectations = Join-Path $repoRoot "samples/android_packaged_assets_seam/android_seam_expectations.json"
        python tools/ci/run_android_release_shell_seam.py `
            --adb $adb `
            --serial $Serial `
            --apk $apk `
            --package-manifest $packageManifest `
            --expectations $validExpectations `
            --output (Join-Path $evidenceRoot "valid-recovery") `
            --replace-existing-package `
            --timeout-seconds ([math]::Max(15, $TotalTimeoutSeconds - [math]::Floor($startedAt.Elapsed.TotalSeconds)))
        if ($LASTEXITCODE -ne 0) { throw "IT-022 valid recovery acceptance failed with exit code $LASTEXITCODE" }
    } else {
        python tools/ci/run_android_release_shell_seam.py `
            --adb $adb `
            --serial $Serial `
            --apk $apk `
            --package-manifest $packageManifest `
            --expectations $ExpectationsPath `
            --output $evidenceRoot `
            --timeout-seconds ([math]::Max(15, $TotalTimeoutSeconds - [math]::Floor($startedAt.Elapsed.TotalSeconds)))
        if ($LASTEXITCODE -ne 0) { throw "$testId device acceptance failed with exit code $LASTEXITCODE" }
    }
    Assert-In-Time "device acceptance"
} finally {
    Pop-Location
}
