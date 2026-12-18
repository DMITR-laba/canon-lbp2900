$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$sdk = "$env:LOCALAPPDATA\Android\Sdk"
$bt = "$sdk\build-tools\35.0.1"
$platformJar = "$sdk\platforms\android-35\android.jar"

$aapt2 = "$bt\aapt2.exe"
$d8 = "$bt\d8.bat"
$zipalign = "$bt\zipalign.exe"
$apksigner = "$bt\apksigner.bat"

$buildDir = "$root\build"
$genDir = "$buildDir\gen"
$resFlatDir = "$buildDir\res_flat"
$classesDir = "$buildDir\classes"
$dexDir = "$buildDir\dex"
$distDir = "$root\dist"

Remove-Item -Recurse -Force $buildDir -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $genDir, $resFlatDir, $classesDir, $dexDir, $distDir | Out-Null

Write-Host "[1/6] Compiling resources with aapt2..."
Get-ChildItem "$root\res" -Recurse -File | ForEach-Object {
    & $aapt2 compile $_.FullName -o $resFlatDir
    if ($LASTEXITCODE -ne 0) { throw "aapt2 compile failed on $($_.FullName)" }
}

$flatFiles = Get-ChildItem $resFlatDir -File | ForEach-Object { $_.FullName }

Write-Host "[2/6] Linking resources and generating R.java..."
& $aapt2 link `
    -o "$buildDir\unsigned_res.apk" `
    --manifest "$root\AndroidManifest.xml" `
    -I $platformJar `
    -A "$root\assets" `
    --java $genDir `
    --auto-add-overlay `
    @flatFiles
if ($LASTEXITCODE -ne 0) { throw "aapt2 link failed" }

Write-Host "[3/6] Compiling Java sources..."
$javaFiles = @(Get-ChildItem "$genDir", "$root\src" -Recurse -Filter "*.java" | ForEach-Object { $_.FullName })
$lambdaStubs = "$bt\core-lambda-stubs.jar"
& javac -source 1.8 -target 1.8 -encoding UTF-8 -bootclasspath "$platformJar;$lambdaStubs" -d $classesDir @javaFiles
if ($LASTEXITCODE -ne 0) { throw "javac failed" }

Write-Host "[4/6] Converting classes to DEX with d8..."
$classFiles = @(Get-ChildItem $classesDir -Recurse -Filter "*.class" | ForEach-Object { $_.FullName })
& $d8 --min-api 26 --lib $platformJar --output $dexDir @classFiles
if ($LASTEXITCODE -ne 0) { throw "d8 failed" }

Write-Host "[5/6] Packaging APK and running zipalign..."
Add-Type -AssemblyName System.IO.Compression, System.IO.Compression.FileSystem
Copy-Item "$buildDir\unsigned_res.apk" "$buildDir\unaligned.apk" -Force
$zip = [System.IO.Compression.ZipFile]::Open("$buildDir\unaligned.apk", [System.IO.Compression.ZipArchiveMode]::Update)
try {
    $dexBytes = [System.IO.File]::ReadAllBytes("$dexDir\classes.dex")
    $entry = $zip.CreateEntry("classes.dex")
    $stream = $entry.Open()
    $stream.Write($dexBytes, 0, $dexBytes.Length)
    $stream.Dispose()
} finally {
    $zip.Dispose()
}

$alignedApk = "$buildDir\aligned.apk"
& $zipalign -f -p 4 "$buildDir\unaligned.apk" $alignedApk
if ($LASTEXITCODE -ne 0) { throw "zipalign failed" }

Write-Host "[6/6] Signing APK..."
$keystore = "$root\canon-mobile.jks"
if (-not (Test-Path $keystore)) {
    $keytoolCmd = Get-Command keytool -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source
    if (-not $keytoolCmd) {
        $keytoolCmd = Get-ChildItem "C:\Program Files\Java", "C:\Program Files\Eclipse Adoptium", "C:\Program Files\Android\Android Studio\jbr" -Recurse -Filter "keytool.exe" -ErrorAction SilentlyContinue | Select-Object -First 1 -ExpandProperty FullName
    }
    if (-not $keytoolCmd) { throw "keytool.exe not found" }
    & $keytoolCmd -genkeypair -v -keystore $keystore -storepass canon2900 -keypass canon2900 `
        -alias canon -keyalg RSA -keysize 2048 -validity 10000 `
        -dname "CN=Canon LBP2900 Studio, OU=Mobile, O=Local, C=RU"
    if ($LASTEXITCODE -ne 0) { throw "keytool failed" }
}

$finalApk = "$distDir\CanonLbp2900-Mobile.apk"
& $apksigner sign --ks $keystore --ks-key-alias canon --ks-pass pass:canon2900 --key-pass pass:canon2900 --out $finalApk $alignedApk
if ($LASTEXITCODE -ne 0) { throw "apksigner sign failed" }

& $apksigner verify --print-certs $finalApk
if ($LASTEXITCODE -ne 0) { throw "apksigner verify failed" }

Get-Item $finalApk | Select-Object FullName, Length
