#Requires -Version 5.1
<#
.SYNOPSIS
    Assemble and package the Vibe-CN Windows x64 Dual-Engine Portable Edition (.exe SFX + .zip).
.PARAMETER ModelsCache
    Folder containing cached external models & binaries (yt-dlp.exe, ggml-*.bin, nemotron-*.gguf, sherpa-bench\...).
.PARAMETER OutDir
    Destination directory for staging and final packaged archives.
.PARAMETER SkipArchive
    Only assemble the portable folder without compressing .exe / .zip archives.
#>
param(
    [string]$ModelsCache = "",
    [string]$OutDir = "",
    [switch]$SkipArchive
)

$ErrorActionPreference = 'Stop'

$Repo = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
if ([string]::IsNullOrWhiteSpace($ModelsCache)) {
    $ModelsCache = Join-Path (Split-Path -Parent $Repo) "models-cache"
}
if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $Repo "dist"
}

$SherpaCache = Join-Path $ModelsCache "sherpa-bench"
$StageRoot = Join-Path $OutDir "staging"
$BundleDir = Join-Path $StageRoot "Vibe-CN-DualEngine"
$LangPackDir = Join-Path $OutDir "vibe-3.4.0-zh-CN-langpack"
$SevenZip = "C:\Program Files\7-Zip\7z.exe"
$SevenZipSfx = "C:\Program Files\7-Zip\7z.sfx"

$Version = "3.4.0"
$BaseName = "Vibe-$Version-zh-CN-DualEngine-Portable"

Write-Host "=== 1. Verify build artifacts, sherpa-onnx runtime & models ==="
$VibeExe = Join-Path $Repo "target\release\vibe.exe"
$ServerExe = Join-Path $Repo "desktop\src-tauri\binaries\vibe-server-x86_64-pc-windows-msvc.exe"
$FfmpegExe = Join-Path $Repo "desktop\src-tauri\binaries\ffmpeg-x86_64-pc-windows-msvc.exe"
$YtdlpExe = Join-Path $ModelsCache "yt-dlp.exe"
$YtdlpExpectedSha = "622ed48023cac1daa52a3bf3a6ac38f03514de214b5f0fa069389fd0f6d17e5c"
$SherpaDllDir = Join-Path $SherpaCache "bin\sherpa-onnx-v2.0.3-win-x64-shared-MD-MinSizeRel-no-tts\lib"

foreach ($f in @(
    $VibeExe,
    $ServerExe,
    $FfmpegExe,
    $YtdlpExe,
    (Join-Path $SherpaDllDir "sherpa-onnx-c-api.dll"),
    (Join-Path $SherpaDllDir "onnxruntime.dll"),
    (Join-Path $SherpaDllDir "onnxruntime_providers_shared.dll")
)) {
    if (-not (Test-Path $f)) { throw "Missing required binary: $f" }
}

$YtdlpSha = (Get-FileHash -Algorithm SHA256 $YtdlpExe).Hash.ToLower()
if ($YtdlpSha -ne $YtdlpExpectedSha) {
    throw "SHA-256 mismatch for yt-dlp.exe: got $YtdlpSha expected $YtdlpExpectedSha"
}
Write-Host "  OK yt-dlp.exe ($([math]::Round((Get-Item $YtdlpExe).Length / 1MB, 1)) MB)"

$FfVer = (& $FfmpegExe -version 2>&1 | Select-Object -First 4) -join "`n"
if ($FfVer -match '--enable-gpl|--enable-nonfree') {
    throw "Compliance guardrail: ffmpeg.exe must be an LGPL build (no --enable-gpl or --enable-nonfree)."
}
Write-Host "  OK LGPL ffmpeg.exe ($([math]::Round((Get-Item $FfmpegExe).Length / 1MB, 1)) MB)"

$ExpectedGgmlModels = @(
    @{ Name = "ggml-small.bin"; Sha = "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b" },
    @{ Name = "ggml-silero-v6.2.0.bin"; Sha = "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987" },
    @{ Name = "nemotron-3-diarization-Q8_0.gguf"; Sha = "a25f026847d765c8661fd5095c73a0e5f20d310dcb8249c654e3828592a2fc73" }
)

foreach ($m in $ExpectedGgmlModels) {
    $path = Join-Path $ModelsCache $m.Name
    if (-not (Test-Path $path)) { throw "Missing model file: $path" }
    $hash = (Get-FileHash -Algorithm SHA256 $path).Hash.ToLower()
    if ($hash -ne $m.Sha) { throw "SHA-256 mismatch for $($m.Name): got $hash expected $($m.Sha)" }
    Write-Host "  OK GGML/GGUF model: $($m.Name) ($([math]::Round((Get-Item $path).Length / 1MB, 1)) MB)"
}

$FireRedSrc = Join-Path $SherpaCache "sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26"
$SenseVoiceSrc = Join-Path $SherpaCache "sensevoice-int8-2024"
$VadSrc = Join-Path $SherpaCache "vad\silero_vad.onnx"
$PunctSrc = Join-Path $SherpaCache "sherpa-onnx-punct-ct-transformer-zh-en-vocab272727-2024-04-12-int8\model.int8.onnx"
$DiarSegSrc = Join-Path $SherpaCache "diarize\sherpa-onnx-pyannote-segmentation-3-0\model.onnx"
$DiarEmbSrc = Join-Path $SherpaCache "diarize\3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx"

foreach ($f in @(
    (Join-Path $FireRedSrc "encoder.int8.onnx"),
    (Join-Path $FireRedSrc "decoder.int8.onnx"),
    (Join-Path $FireRedSrc "tokens.txt"),
    (Join-Path $SenseVoiceSrc "model.int8.onnx"),
    (Join-Path $SenseVoiceSrc "tokens.txt"),
    $VadSrc,
    $PunctSrc,
    $DiarSegSrc,
    $DiarEmbSrc
)) {
    if (-not (Test-Path $f)) { throw "Missing sherpa asset: $f" }
    Write-Host "  OK sherpa asset: $(Split-Path -Leaf $f) ($([math]::Round((Get-Item $f).Length / 1MB, 1)) MB)"
}

Write-Host "=== 2. Assemble clean portable dual-engine folder ($BundleDir) ==="
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
if (Test-Path $StageRoot) { Remove-Item -Recurse -Force $StageRoot }
New-Item -ItemType Directory -Force -Path `
    $BundleDir,
    (Join-Path $BundleDir "sherpa"),
    (Join-Path $BundleDir "models"),
    (Join-Path $BundleDir "models\sherpa\firered-asr2-aed"),
    (Join-Path $BundleDir "models\sherpa\sensevoice-small"),
    (Join-Path $BundleDir "models\sherpa\vad"),
    (Join-Path $BundleDir "models\sherpa\punct-ct-transformer"),
    (Join-Path $BundleDir "models\sherpa\diarize"),
    (Join-Path $BundleDir "data") | Out-Null

Copy-Item $VibeExe (Join-Path $BundleDir "Vibe.exe") -Force
Copy-Item $ServerExe (Join-Path $BundleDir "vibe-server.exe") -Force
Copy-Item $FfmpegExe (Join-Path $BundleDir "ffmpeg.exe") -Force
Copy-Item $YtdlpExe (Join-Path $BundleDir "yt-dlp.exe") -Force

foreach ($dll in @("sherpa-onnx-c-api.dll", "onnxruntime.dll", "onnxruntime_providers_shared.dll")) {
    Copy-Item (Join-Path $SherpaDllDir $dll) (Join-Path $BundleDir "sherpa\$dll") -Force
}

# App-local Visual C++ Desktop Runtime DLLs (exclude OneCore)
$CrtCandidates = Get-ChildItem "C:\Program Files (x86)\Microsoft Visual Studio" -Recurse -Filter "vcruntime140.dll" -ErrorAction SilentlyContinue |
    Where-Object { $_.FullName -match '\\x64\\Microsoft\.VC\d+\.CRT\\' -and $_.FullName -notmatch '\\onecore\\' } |
    Select-Object -First 1
if ($CrtCandidates) {
    $CrtDir = $CrtCandidates.Directory.FullName
    Write-Host "  Bundling app-local VC++ CRT DLLs from: $CrtDir"
    foreach ($dll in @("vcruntime140.dll", "vcruntime140_1.dll", "msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll", "concrt140.dll")) {
        $src = Join-Path $CrtDir $dll
        if (Test-Path $src) {
            Copy-Item $src (Join-Path $BundleDir $dll) -Force
            Copy-Item $src (Join-Path $BundleDir "sherpa\$dll") -Force
        }
    }
}

Copy-Item (Join-Path $FireRedSrc "encoder.int8.onnx") (Join-Path $BundleDir "models\sherpa\firered-asr2-aed\encoder.int8.onnx") -Force
Copy-Item (Join-Path $FireRedSrc "decoder.int8.onnx") (Join-Path $BundleDir "models\sherpa\firered-asr2-aed\decoder.int8.onnx") -Force
Copy-Item (Join-Path $FireRedSrc "tokens.txt") (Join-Path $BundleDir "models\sherpa\firered-asr2-aed\tokens.txt") -Force

Copy-Item (Join-Path $SenseVoiceSrc "model.int8.onnx") (Join-Path $BundleDir "models\sherpa\sensevoice-small\model.int8.onnx") -Force
Copy-Item (Join-Path $SenseVoiceSrc "tokens.txt") (Join-Path $BundleDir "models\sherpa\sensevoice-small\tokens.txt") -Force

Copy-Item $VadSrc (Join-Path $BundleDir "models\sherpa\vad\silero_vad.onnx") -Force
Copy-Item $PunctSrc (Join-Path $BundleDir "models\sherpa\punct-ct-transformer\model.int8.onnx") -Force
Copy-Item $DiarSegSrc (Join-Path $BundleDir "models\sherpa\diarize\pyannote-segmentation-3-0.onnx") -Force
Copy-Item $DiarEmbSrc (Join-Path $BundleDir "models\sherpa\diarize\3dspeaker_campplus_zh.onnx") -Force

$Utf8NoBom = New-Object System.Text.UTF8Encoding($false)

$FireRedManifest = @'
{
  "version": 1,
  "id": "firered-asr2-aed-zh",
  "name": "FireRedASR2-AED（2026 · 中文与20+方言 · 自动标点）",
  "engine": "fire_red_asr",
  "encoder": "sherpa/firered-asr2-aed/encoder.int8.onnx",
  "decoder": "sherpa/firered-asr2-aed/decoder.int8.onnx",
  "tokens": "sherpa/firered-asr2-aed/tokens.txt",
  "vad": "sherpa/vad/silero_vad.onnx",
  "punctuation": "sherpa/punct-ct-transformer/model.int8.onnx",
  "diarize_segmentation": "sherpa/diarize/pyannote-segmentation-3-0.onnx",
  "diarize_embedding": "sherpa/diarize/3dspeaker_campplus_zh.onnx",
  "languages": ["zh", "en"],
  "num_threads": 0
}
'@
[System.IO.File]::WriteAllText((Join-Path $BundleDir "models\firered-asr2-aed-zh.sherpa"), $FireRedManifest, $Utf8NoBom)

$SenseVoiceManifest = @'
{
  "version": 1,
  "id": "sensevoice-small",
  "name": "SenseVoiceSmall（极速 · 中/粤/英/日/韩）",
  "engine": "sense_voice",
  "model": "sherpa/sensevoice-small/model.int8.onnx",
  "tokens": "sherpa/sensevoice-small/tokens.txt",
  "vad": "sherpa/vad/silero_vad.onnx",
  "diarize_segmentation": "sherpa/diarize/pyannote-segmentation-3-0.onnx",
  "diarize_embedding": "sherpa/diarize/3dspeaker_campplus_zh.onnx",
  "use_itn": true,
  "default_language": "zh",
  "languages": ["zh", "yue", "en", "ja", "ko"],
  "num_threads": 0
}
'@
[System.IO.File]::WriteAllText((Join-Path $BundleDir "models\sensevoice-small.sherpa"), $SenseVoiceManifest, $Utf8NoBom)

foreach ($m in $ExpectedGgmlModels) {
    Copy-Item (Join-Path $ModelsCache $m.Name) (Join-Path $BundleDir "models\$($m.Name)") -Force
}

Set-Content -Path (Join-Path $BundleDir "portable.flag") -Encoding UTF8 -Value @(
    "Vibe v$Version 中文方言双引擎便携整合版标记文件（请勿删除）。"
    "存在此文件或同级 models 目录时，配置、日志、项目与模型均保存在当前目录，不写入系统盘 AppData。"
)

Copy-Item (Join-Path $Repo "LICENSE") (Join-Path $BundleDir "LICENSE-Vibe-MIT.txt") -Force
Copy-Item (Join-Path $Repo "THIRD_PARTY_LICENSES.txt") (Join-Path $BundleDir "THIRD_PARTY_LICENSES.txt") -Force
Copy-Item (Join-Path $Repo "README.md") (Join-Path $BundleDir "使用说明.md") -Force

if (Test-Path $LangPackDir) { Remove-Item -Recurse -Force $LangPackDir }
New-Item -ItemType Directory -Force -Path $LangPackDir | Out-Null
Copy-Item (Join-Path $Repo "i18n\desktop\zh-CN.json") (Join-Path $LangPackDir "zh-CN.json") -Force
Copy-Item (Join-Path $Repo "i18n\desktop\en-US.json") (Join-Path $LangPackDir "en-US.reference.json") -Force
Copy-Item (Join-Path $Repo "i18n\locales.json") (Join-Path $LangPackDir "locales.json") -Force

if ($SkipArchive) {
    Write-Host "SkipArchive set; dual-engine portable folder is ready at $BundleDir"
    exit 0
}

Write-Host "=== 3. Pack 7z SFX (.exe) and standard .zip ==="
$Archive7z = Join-Path $OutDir "$BaseName.7z"
$SfxExe = Join-Path $OutDir "$BaseName.exe"
$ZipFile = Join-Path $OutDir "$BaseName.zip"
$LocalizedSfx = Join-Path $OutDir "7z-cn.sfx"

foreach ($old in @($Archive7z, $SfxExe, $ZipFile, $LocalizedSfx)) {
    if (Test-Path $old) { Remove-Item -Force $old }
}

python -c @"
src = open(r'$SevenZipSfx', 'rb').read()
buf = bytearray(src)
replacements = [
    ('7-Zip self-extracting archive', 'Vibe 中文双引擎便携版自解压'),
    ('E&xtract to:', '解压目录(&X):'),
    ('Extract', '开始解压'),
    ('Cancel', '取消'),
    ('Progress', '正在解压'),
    ('&Background', '后台运行(&B)'),
    ('&Pause', '暂停(&P)'),
    ('Elapsed time:', '已用时间：'),
    ('Remaining time:', '剩余时间：'),
    ('Files:', '文件数：'),
    ('Errors:', '错误数：'),
    ('Total size:', '总大小：'),
    ('Speed:', '速度：'),
    ('Processed:', '已处理：'),
    ('Compressed size:', '压缩大小：'),
    ('Compression ratio:', '压缩率：'),
    ('Confirm File Replace', '确认替换已有文件'),
    ('&Yes', '是'),
    ('Yes to &All', '全部替换(&A)'),
    ('&No', '否'),
    ('No to A&ll', '全部跳过(&L)'),
    ('&Cancel', '取消(&C)'),
    ('Extracting', '正在解压'),
]
for old, new in replacements:
    assert len(new) <= len(old)
    old_b = (old + '\0').encode('utf-16le')
    new_b = (new.ljust(len(old), ' ') + '\0').encode('utf-16le')
    idx = 0
    while True:
        pos = buf.find(old_b, idx)
        if pos == -1: break
        buf[pos:pos+len(old_b)] = new_b
        idx = pos + len(old_b)
open(r'$LocalizedSfx', 'wb').write(buf)
"@
if ($LASTEXITCODE -ne 0) { throw "Failed to build localized SFX stub" }

Push-Location $StageRoot
try {
    & $SevenZip a -t7z -m0=lzma2 -mx=5 -md=32m -mmt=on $Archive7z "Vibe-CN-DualEngine"
    if ($LASTEXITCODE -ne 0) { throw "7z compression failed" }
    cmd /c "copy /b `"$LocalizedSfx`" + `"$Archive7z`" `"$SfxExe`""
    if ($LASTEXITCODE -ne 0) { throw "SFX assembly failed" }
    & $SevenZip t $SfxExe
    if ($LASTEXITCODE -ne 0) { throw "SFX integrity test failed" }

    & $SevenZip a -tzip -mx=5 -mmt=on $ZipFile "Vibe-CN-DualEngine"
    if ($LASTEXITCODE -ne 0) { throw "ZIP compression failed" }
    & $SevenZip t $ZipFile
    if ($LASTEXITCODE -ne 0) { throw "ZIP integrity test failed" }
} finally {
    Pop-Location
}

Remove-Item -Force $Archive7z, $LocalizedSfx -ErrorAction SilentlyContinue

$SumFile = Join-Path $OutDir "SHA256SUMS-DualEngine.txt"
$Sums = @()
foreach ($out in @($SfxExe, $ZipFile)) {
    $h = (Get-FileHash -Algorithm SHA256 $out).Hash.ToLower()
    $Sums += "$h  $(Split-Path -Leaf $out)"
}
Set-Content -Path $SumFile -Encoding UTF8 -Value $Sums
Write-Host "=== DUAL-ENGINE PACKAGING COMPLETE ==="
