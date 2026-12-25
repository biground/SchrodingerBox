param(
    [switch]$Release,
    [switch]$DebugRust
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$PeerClientManifest = Join-Path $RepoRoot "mobile\peer-client\Cargo.toml"
$AndroidDir = Join-Path $RepoRoot "mobile\android"
$JniLibsDir = Join-Path $AndroidDir "app\src\main\jniLibs\arm64-v8a"

function Find-Jdk17 {
    if ($env:JAVA_HOME -and (Test-Path (Join-Path $env:JAVA_HOME "bin\java.exe"))) {
        return $env:JAVA_HOME
    }
    $candidates = @(
        "C:\Program Files\Eclipse Adoptium\jdk-17*",
        "C:\Program Files\Microsoft\jdk-17*",
        "C:\Program Files\Java\jdk-17*",
        "C:\Program Files\Android\Android Studio\jbr"
    )
    foreach ($pattern in $candidates) {
        $found = Get-ChildItem -Path $pattern -Directory -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($found -and (Test-Path (Join-Path $found.FullName "bin\java.exe"))) {
            return $found.FullName
        }
    }
    throw "JDK 17 not found. Please set JAVA_HOME to your OpenJDK 17 directory."
}

function Find-AndroidSdk {
    foreach ($candidate in @($env:ANDROID_HOME, $env:ANDROID_SDK_ROOT, (Join-Path $env:LOCALAPPDATA "Android\Sdk"))) {
        if ($candidate -and (Test-Path $candidate)) {
            return $candidate
        }
    }
    throw "Android SDK not found. Please set ANDROID_HOME."
}

function Find-AndroidNdk([string]$SdkRoot) {
    $preferred = Join-Path $SdkRoot "ndk\28.2.13676358"
    if (Test-Path $preferred) {
        return $preferred
    }
    $ndkParent = Join-Path $SdkRoot "ndk"
    if (Test-Path $ndkParent) {
        $latest = Get-ChildItem -Path $ndkParent -Directory | Sort-Object Name -Descending | Select-Object -First 1
        if ($latest) {
            return $latest.FullName
        }
    }
    throw "Android NDK not found under $ndkParent."
}

$JdkHome = Find-Jdk17
$AndroidSdk = Find-AndroidSdk
$AndroidNdk = Find-AndroidNdk $AndroidSdk

$env:JAVA_HOME = $JdkHome
$env:ANDROID_HOME = $AndroidSdk
$env:ANDROID_SDK_ROOT = $AndroidSdk
$env:ANDROID_NDK_HOME = $AndroidNdk
$env:PATH = "$(Join-Path $JdkHome 'bin');$env:PATH"

$LlvmBin = Join-Path $AndroidNdk "toolchains\llvm\prebuilt\windows-x86_64\bin"
$ClangCmd = Join-Path $LlvmBin "aarch64-linux-android28-clang.cmd"
$ArExe = Join-Path $LlvmBin "llvm-ar.exe"

if (-not (Test-Path $ClangCmd)) {
    throw "NDK clang linker not found at $ClangCmd"
}

$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = $ClangCmd
$env:CC_aarch64_linux_android = $ClangCmd
$env:AR_aarch64_linux_android = $ArExe

Write-Host "[1/3] Building Rust mobile/peer-client for aarch64-linux-android..." -ForegroundColor Cyan
Write-Host "      JAVA_HOME=$JdkHome"
Write-Host "      ANDROID_HOME=$AndroidSdk"
Write-Host "      ANDROID_NDK_HOME=$AndroidNdk"

$CargoArgs = @("build", "--manifest-path", $PeerClientManifest, "--target", "aarch64-linux-android")
$RustProfileDir = "release"
if ($DebugRust) {
    $RustProfileDir = "debug"
} else {
    $CargoArgs += "--release"
}

& cargo @CargoArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}

$CargoTargetRoot = if (-not [string]::IsNullOrWhiteSpace($env:CARGO_TARGET_DIR)) {
    $env:CARGO_TARGET_DIR
} else {
    Join-Path $RepoRoot "mobile\peer-client\target"
}
$SoSource = Join-Path $CargoTargetRoot "aarch64-linux-android\$RustProfileDir\libp4d_mobile_peer_client.so"
if (-not (Test-Path $SoSource)) {
    throw "Expected JNI shared library not found at $SoSource"
}

Write-Host "[2/3] Copying libp4d_mobile_peer_client.so into jniLibs/arm64-v8a..." -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $JniLibsDir | Out-Null
$LegacySo = Join-Path $JniLibsDir "libsb_mobile_peer_client.so"
if (Test-Path $LegacySo) {
    Remove-Item -Force $LegacySo
}
Copy-Item -Force $SoSource (Join-Path $JniLibsDir "libp4d_mobile_peer_client.so")

# Forward HTTP(S)_PROXY to Gradle via GRADLE_OPTS when present
$ProxyOpts = @()
foreach ($entry in @(
    @{ Env = $env:HTTP_PROXY; Scheme = "http" },
    @{ Env = $env:HTTPS_PROXY; Scheme = "https" }
)) {
    if (-not [string]::IsNullOrWhiteSpace($entry.Env)) {
        try {
            $uri = [System.Uri]$entry.Env
            if (-not [string]::IsNullOrWhiteSpace($uri.Host) -and $uri.Port -gt 0) {
                $ProxyOpts += "-D$($entry.Scheme).proxyHost=$($uri.Host)"
                $ProxyOpts += "-D$($entry.Scheme).proxyPort=$($uri.Port)"
            }
        } catch {
            Write-Warning "Ignoring malformed $($entry.Scheme.ToUpper())_PROXY value: $($entry.Env)"
        }
    }
}
if ($ProxyOpts.Count -gt 0) {
    $joinedProxy = $ProxyOpts -join " "
    if ([string]::IsNullOrWhiteSpace($env:GRADLE_OPTS)) {
        $env:GRADLE_OPTS = $joinedProxy
    } elseif ($env:GRADLE_OPTS -notmatch "proxyHost=") {
        $env:GRADLE_OPTS = "$($env:GRADLE_OPTS) $joinedProxy"
    }
}

$GradleTask = if ($Release) { "assembleRelease" } else { "assembleDebug" }
Write-Host "[3/3] Running Gradle $GradleTask..." -ForegroundColor Cyan

Push-Location $AndroidDir
try {
    & .\gradlew.bat $GradleTask --no-daemon
    if ($LASTEXITCODE -ne 0) {
        throw "Gradle $GradleTask failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

$ApkDir = if ($Release) {
    Join-Path $AndroidDir "app\build\outputs\apk\release"
} else {
    Join-Path $AndroidDir "app\build\outputs\apk\debug"
}

$ApkFile = Get-ChildItem -Path $ApkDir -Filter "*.apk" -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $ApkFile) {
    throw "APK output not found under $ApkDir"
}

$SizeMb = [Math]::Round($ApkFile.Length / 1MB, 2)
Write-Host ""
Write-Host "Build succeeded!" -ForegroundColor Green
Write-Host "APK Path: $($ApkFile.FullName)" -ForegroundColor Green
Write-Host "APK Size: $SizeMb MB" -ForegroundColor Green
