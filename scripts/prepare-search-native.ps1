[CmdletBinding()]
param(
    [string]$OutputDirectory = (Join-Path $PSScriptRoot '../target/search-native'),
    [string]$CMake = 'cmake',
    [string]$Generator = 'Visual Studio 17 2022'
)

$ErrorActionPreference = 'Stop'
if ($CMake -eq 'cmake' -and !(Get-Command cmake -ErrorAction SilentlyContinue)) {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $CMake = & $vswhere -latest -products '*' -find 'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe' |
        Select-Object -First 1
    if (!$CMake) { throw 'Install the CMake tools for Windows component in Visual Studio Build Tools.' }
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
$sources = Join-Path $OutputDirectory 'sources'
$prefix = Join-Path $OutputDirectory 'install'
$models = Join-Path $OutputDirectory 'models'
$pdfium = Join-Path $OutputDirectory 'pdfium'
$licenses = Join-Path $OutputDirectory 'licenses'
New-Item -ItemType Directory -Force $sources, $models, $pdfium, $licenses | Out-Null

function Invoke-Native {
    param([string]$Command, [string[]]$Arguments)
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "$Command failed with exit code $LASTEXITCODE"
    }
}

function Get-PinnedFile {
    param([string]$Url, [string]$Path, [string]$Sha256)
    if (!(Test-Path -LiteralPath $Path -PathType Leaf)) {
        Invoke-Native 'curl.exe' @('--fail', '--location', '--retry', '3', '--output', $Path, $Url)
    }
    $actual = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash
    if ($actual -ne $Sha256) {
        throw "Checksum mismatch for $Path"
    }
}

$pdfiumArchive = Join-Path $sources 'pdfium-7809.tgz'
Get-PinnedFile 'https://github.com/kognitos/pdfium-static/releases/download/chromium/7809/pdfium-win-x64-static.tgz' $pdfiumArchive '5CA9A715255250A58EE569944ABDB6516C92317F1571E366321780A94E83B6D6'
if (!(Test-Path (Join-Path $pdfium 'lib/pdfium.lib'))) {
    Invoke-Native 'tar.exe' @('-xf', $pdfiumArchive, '-C', $pdfium)
}

$leptArchive = Join-Path $sources 'leptonica-1.85.0.tgz'
$tessArchive = Join-Path $sources 'tesseract-5.5.0.tgz'
Get-PinnedFile 'https://codeload.github.com/DanBloomberg/leptonica/tar.gz/refs/tags/1.85.0' $leptArchive 'C01376BCE0379D4EA4BC2EC5D5CBDDAA49E2F06F88242619AB8C059E21ADF233'
Get-PinnedFile 'https://codeload.github.com/tesseract-ocr/tesseract/tar.gz/refs/tags/5.5.0' $tessArchive 'F2FB34CA035B6D087A42875A35A7A5C4155FA9979C6132365B1E5A28EBC3FC11'
Get-PinnedFile 'https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/4.1.0/eng.traineddata' (Join-Path $models 'eng.traineddata') '7D4322BD2A7749724879683FC3912CB542F19906C83BCC1A52132556427170B2'
Get-PinnedFile 'https://raw.githubusercontent.com/tesseract-ocr/tessdata_fast/4.1.0/kor.traineddata' (Join-Path $models 'kor.traineddata') '6B85E11D9BBF07863B97B3523B1B112844C43E713DF8B66418A081FD1060B3B2'

$leptSource = Join-Path $sources 'leptonica-1.85.0'
$tessSource = Join-Path $sources 'tesseract-5.5.0'
if (!(Test-Path (Join-Path $leptSource 'CMakeLists.txt'))) {
    Invoke-Native 'tar.exe' @('-xf', $leptArchive, '-C', $sources)
}
if (!(Test-Path (Join-Path $tessSource 'CMakeLists.txt'))) {
    Invoke-Native 'tar.exe' @('-xf', $tessArchive, '-C', $sources)
}

if (!(Test-Path (Join-Path $prefix 'lib/leptonica-1.85.0.lib'))) {
    $build = Join-Path $OutputDirectory 'build-lept'
    Invoke-Native $CMake @('-S', $leptSource, '-B', $build, '-G', $Generator, '-A', 'x64',
        "-DCMAKE_INSTALL_PREFIX=$prefix", '-DSW_BUILD=OFF', '-DBUILD_SHARED_LIBS=OFF',
        '-DCMAKE_POLICY_DEFAULT_CMP0091=NEW', '-DCMAKE_MSVC_RUNTIME_LIBRARY=MultiThreaded',
        '-DENABLE_ZLIB=OFF', '-DENABLE_PNG=OFF',
        '-DENABLE_GIF=OFF', '-DENABLE_JPEG=OFF', '-DENABLE_TIFF=OFF', '-DENABLE_WEBP=OFF',
        '-DENABLE_OPENJPEG=OFF')
    Invoke-Native $CMake @('--build', $build, '--config', 'Release', '--target', 'install', '--parallel')
}
if (!(Test-Path (Join-Path $prefix 'lib/tesseract55.lib'))) {
    $build = Join-Path $OutputDirectory 'build-tess'
    Invoke-Native $CMake @('-S', $tessSource, '-B', $build, '-G', $Generator, '-A', 'x64',
        "-DCMAKE_INSTALL_PREFIX=$prefix", "-DCMAKE_PREFIX_PATH=$prefix", '-DSW_BUILD=OFF',
        '-DBUILD_SHARED_LIBS=OFF', '-DWIN32_MT_BUILD=ON', '-DOPENMP_BUILD=OFF',
        '-DGRAPHICS_DISABLED=ON', '-DBUILD_TRAINING_TOOLS=OFF', '-DDISABLE_ARCHIVE=ON',
        '-DDISABLE_CURL=ON', '-DDISABLED_LEGACY_ENGINE=ON', '-DINSTALL_CONFIGS=OFF')
    Invoke-Native $CMake @('--build', $build, '--config', 'Release', '--target', 'install', '--parallel')
}

$pdfiumNotices = Join-Path $licenses 'PDFium-dependencies'
New-Item -ItemType Directory -Force $pdfiumNotices | Out-Null
Get-ChildItem -LiteralPath (Join-Path $pdfium 'licenses') | Copy-Item -Destination $pdfiumNotices -Recurse -Force
Copy-Item -LiteralPath (Join-Path $pdfium 'LICENSE') -Destination (Join-Path $licenses 'PDFium.txt') -Force
Copy-Item -LiteralPath (Join-Path $leptSource 'leptonica-license.txt') -Destination (Join-Path $licenses 'Leptonica.txt') -Force
Copy-Item -LiteralPath (Join-Path $tessSource 'LICENSE') -Destination (Join-Path $licenses 'Tesseract-and-models.txt') -Force

$env:PDFIUM_STATIC_LIB_PATH = Join-Path $pdfium 'lib'
$env:WINFINDER_OCR_NATIVE = $prefix
$env:WINFINDER_OCR_MODELS = $models
if ($env:GITHUB_ENV) {
    @(
        "PDFIUM_STATIC_LIB_PATH=$env:PDFIUM_STATIC_LIB_PATH"
        "WINFINDER_OCR_NATIVE=$env:WINFINDER_OCR_NATIVE"
        "WINFINDER_OCR_MODELS=$env:WINFINDER_OCR_MODELS"
        "WINFINDER_NATIVE_LICENSES=$licenses"
    ) | Add-Content -LiteralPath $env:GITHUB_ENV -Encoding utf8
}
