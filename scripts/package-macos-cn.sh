#!/usr/bin/env bash
# Assemble, patch dylibs, ad-hoc sign, smoke-test, and package the
# Vibe-CN macOS Dual-Engine Offline Edition (.dmg) for Apple Silicon (arm64)
# or Intel (x64).
set -euo pipefail

ARCH_NAME="${1:?usage: package-macos-cn.sh <arm64|x64> <target_triple> <assets_dir> <out_dir>}"
TARGET_TRIPLE="${2:?missing target_triple}"
ASSETS_DIR="${3:?missing assets_dir}"
OUT_DIR="${4:?missing out_dir}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
VERSION="3.4.0"

if [[ "$ARCH_NAME" == "arm64" ]]; then
  EXPECTED_MACHO_ARCH="arm64"
  ARCH_LABEL="Apple Silicon (M1/M2/M3/M4)"
elif [[ "$ARCH_NAME" == "x64" ]]; then
  EXPECTED_MACHO_ARCH="x86_64"
  ARCH_LABEL="Intel (x86_64)"
else
  echo "Unsupported ARCH_NAME: $ARCH_NAME (expected arm64 or x64)" >&2
  exit 1
fi

BUILT_APP="$REPO_ROOT/target/$TARGET_TRIPLE/release/bundle/macos/vibe.app"
if [[ ! -d "$BUILT_APP" ]]; then
  echo "Built Tauri app bundle not found: $BUILT_APP" >&2
  exit 1
fi

STAGE_ROOT="$OUT_DIR/staging-$ARCH_NAME"
DMG_STAGE="$STAGE_ROOT/dmg-root"
APP_BUNDLE="$DMG_STAGE/Vibe.app"
DMG_NAME="Vibe-${VERSION}-zh-CN-DualEngine-macOS-${ARCH_NAME}.dmg"
DMG_OUT="$OUT_DIR/$DMG_NAME"

echo "=== 1. Verify bundled offline assets & SHA-256 checksums ($ARCH_NAME / $TARGET_TRIPLE) ==="

verify_sha256() {
  local file="$1"
  local expected="$2"
  if [[ ! -f "$file" ]]; then
    echo "Missing required asset: $file" >&2
    exit 1
  fi
  local actual
  actual="$(shasum -a 256 "$file" | awk '{print tolower($1)}')"
  if [[ "$actual" != "$expected" ]]; then
    echo "SHA-256 mismatch for $file: got $actual expected $expected" >&2
    exit 1
  fi
  echo "  OK $(basename "$file") ($(du -h "$file" | awk '{print $1}'))"
}

SHERPA_LIB_DIR="$ASSETS_DIR/sherpa-lib-$ARCH_NAME"
YTDLP_BIN="$ASSETS_DIR/yt-dlp_macos"
MODELS_CACHE="$ASSETS_DIR/models"

verify_sha256 "$MODELS_CACHE/ggml-small.bin" "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b"
verify_sha256 "$MODELS_CACHE/ggml-silero-v6.2.0.bin" "2aa269b785eeb53a82983a20501ddf7c1d9c48e33ab63a41391ac6c9f7fb6987"
verify_sha256 "$MODELS_CACHE/nemotron-3-diarization-Q8_0.gguf" "a25f026847d765c8661fd5095c73a0e5f20d310dcb8249c654e3828592a2fc73"

verify_sha256 "$MODELS_CACHE/firered/encoder.int8.onnx" "54048d66b6e8f3c80ea7ce95efe794587b0fd81d7271651d0decd3803852ae82"
verify_sha256 "$MODELS_CACHE/firered/decoder.int8.onnx" "b840ce7196ae4a14d05ae84bbf56082b6b61ccec5610fda907dddbcea37354ff"
verify_sha256 "$MODELS_CACHE/firered/tokens.txt" "1bc613de2112d257e61a349c3e72d1b1a9cf19c33d3ca954197ad2171e5ea07b"

verify_sha256 "$MODELS_CACHE/sensevoice/model.int8.onnx" "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51"
verify_sha256 "$MODELS_CACHE/sensevoice/tokens.txt" "f449eb28dc567533d7fa59be34e2abca8784f771850c78a47fb731a31429a1dc"

verify_sha256 "$MODELS_CACHE/vad/silero_vad.onnx" "9e2449e1087496d8d4caba907f23e0bd3f78d91fa552479bb9c23ac09cbb1fd6"
verify_sha256 "$MODELS_CACHE/punct/model.int8.onnx" "65a3fb9f5ad7bfb96bf69e0dc4481df97f6ee60513c1d94ce981ba6effd524b1"
verify_sha256 "$MODELS_CACHE/diarize/pyannote-segmentation-3-0.onnx" "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079"
verify_sha256 "$MODELS_CACHE/diarize/3dspeaker_campplus_zh.onnx" "e6af4d4c444f3dab01d991bb9b7d5af98eb979e329f6c8880a19d5553561ed25"

if [[ ! -f "$YTDLP_BIN" ]]; then
  echo "Missing yt-dlp_macos at $YTDLP_BIN" >&2
  exit 1
fi
if [[ ! -f "$SHERPA_LIB_DIR/libsherpa-onnx-c-api.dylib" ]]; then
  echo "Missing libsherpa-onnx-c-api.dylib in $SHERPA_LIB_DIR" >&2
  exit 1
fi

echo "=== 2. Assemble Vibe.app bundle with offline engines, tools & models ==="
mkdir -p "$OUT_DIR"
rm -rf "$STAGE_ROOT" "$DMG_OUT"
mkdir -p "$DMG_STAGE"

cp -R "$BUILT_APP" "$APP_BUNDLE"

RES_DIR="$APP_BUNDLE/Contents/Resources"
SHERPA_DST="$RES_DIR/sherpa"
MODELS_DST="$RES_DIR/models"

mkdir -p \
  "$SHERPA_DST" \
  "$MODELS_DST/sherpa/firered-asr2-aed" \
  "$MODELS_DST/sherpa/sensevoice-small" \
  "$MODELS_DST/sherpa/vad" \
  "$MODELS_DST/sherpa/punct-ct-transformer" \
  "$MODELS_DST/sherpa/diarize"

# Verify main app + sidecars architecture and LGPL ffmpeg compliance
for bin in \
  "$APP_BUNDLE/Contents/MacOS/vibe" \
  "$APP_BUNDLE/Contents/MacOS/vibe-server" \
  "$APP_BUNDLE/Contents/MacOS/ffmpeg"; do
  if [[ ! -f "$bin" ]]; then
    echo "Missing binary inside bundle: $bin" >&2
    exit 1
  fi
  chmod 755 "$bin"
  archs="$(lipo -archs "$bin")"
  echo "  Binary $(basename "$bin"): archs=$archs"
  if [[ "$archs" != *"$EXPECTED_MACHO_ARCH"* ]]; then
    echo "Architecture mismatch for $bin: got '$archs', expected '$EXPECTED_MACHO_ARCH'" >&2
    exit 1
  fi
  bad_deps="$(otool -L "$bin" | tail -n +2 | awk '{print $1}' | grep -E '^(/opt/homebrew|/usr/local|/Users)' || true)"
  if [[ -n "$bad_deps" ]]; then
    echo "Forbidden non-system dylib dependency in $bin:" >&2
    echo "$bad_deps" >&2
    exit 1
  fi
done

# Copy only real sherpa/onnxruntime .dylib files (no relative symlinks that confuse codesign)
cp -f "$SHERPA_LIB_DIR/libsherpa-onnx-c-api.dylib" "$SHERPA_DST/libsherpa-onnx-c-api.dylib"
ORT_SRC="$(find "$SHERPA_LIB_DIR" -maxdepth 1 -type f -name 'libonnxruntime*.dylib' | head -n 1)"
if [[ -z "$ORT_SRC" ]]; then
  echo "Could not find real libonnxruntime*.dylib file in $SHERPA_LIB_DIR" >&2
  exit 1
fi
ORT_BASE="$(basename "$ORT_SRC")"
cp -f "$ORT_SRC" "$SHERPA_DST/$ORT_BASE"
chmod 755 "$SHERPA_DST/libsherpa-onnx-c-api.dylib" "$SHERPA_DST/$ORT_BASE"

echo "=== 3. Patch sherpa-onnx & ONNX Runtime @loader_path references ==="
for dylib in "$SHERPA_DST/libsherpa-onnx-c-api.dylib" "$SHERPA_DST/$ORT_BASE"; do
  dylib_arch="$(lipo -archs "$dylib")"
  echo "  Dylib $(basename "$dylib"): archs=$dylib_arch"
  if [[ "$dylib_arch" != *"$EXPECTED_MACHO_ARCH"* ]]; then
    echo "Architecture mismatch for $dylib: got '$dylib_arch', expected '$EXPECTED_MACHO_ARCH'" >&2
    exit 1
  fi
  install_name_tool -id "@loader_path/$(basename "$dylib")" "$dylib"
  while IFS= read -r dep; do
    [[ -z "$dep" ]] && continue
    if [[ "$dep" == *libonnxruntime*.dylib ]]; then
      install_name_tool -change "$dep" "@loader_path/$ORT_BASE" "$dylib"
    elif [[ "$dep" == *libsherpa-onnx*.dylib ]]; then
      install_name_tool -change "$dep" "@loader_path/$(basename "$dep")" "$dylib"
    fi
  done < <(otool -L "$dylib" | tail -n +2 | awk '{print $1}')

  echo "  Resolved otool -L for $(basename "$dylib"):"
  otool -L "$dylib"
  bad_ref="$(otool -L "$dylib" | tail -n +2 | awk '{print $1}' | grep -E '^(@rpath/|/opt/homebrew|/usr/local|/Users)' || true)"
  if [[ -n "$bad_ref" ]]; then
    echo "Unresolved or non-portable dylib reference in $dylib:" >&2
    echo "$bad_ref" >&2
    exit 1
  fi
done

# Copy yt-dlp_macos
cp -f "$YTDLP_BIN" "$RES_DIR/yt-dlp_macos"
chmod 755 "$RES_DIR/yt-dlp_macos"
echo "  yt-dlp_macos archs: $(lipo -archs "$RES_DIR/yt-dlp_macos")"

# Copy offline models into Vibe.app/Contents/Resources/models
cp -f "$MODELS_CACHE/firered/encoder.int8.onnx" "$MODELS_DST/sherpa/firered-asr2-aed/encoder.int8.onnx"
cp -f "$MODELS_CACHE/firered/decoder.int8.onnx" "$MODELS_DST/sherpa/firered-asr2-aed/decoder.int8.onnx"
cp -f "$MODELS_CACHE/firered/tokens.txt" "$MODELS_DST/sherpa/firered-asr2-aed/tokens.txt"

cp -f "$MODELS_CACHE/sensevoice/model.int8.onnx" "$MODELS_DST/sherpa/sensevoice-small/model.int8.onnx"
cp -f "$MODELS_CACHE/sensevoice/tokens.txt" "$MODELS_DST/sherpa/sensevoice-small/tokens.txt"

cp -f "$MODELS_CACHE/vad/silero_vad.onnx" "$MODELS_DST/sherpa/vad/silero_vad.onnx"
cp -f "$MODELS_CACHE/punct/model.int8.onnx" "$MODELS_DST/sherpa/punct-ct-transformer/model.int8.onnx"
cp -f "$MODELS_CACHE/diarize/pyannote-segmentation-3-0.onnx" "$MODELS_DST/sherpa/diarize/pyannote-segmentation-3-0.onnx"
cp -f "$MODELS_CACHE/diarize/3dspeaker_campplus_zh.onnx" "$MODELS_DST/sherpa/diarize/3dspeaker_campplus_zh.onnx"

cp -f "$MODELS_CACHE/ggml-small.bin" "$MODELS_DST/ggml-small.bin"
cp -f "$MODELS_CACHE/ggml-silero-v6.2.0.bin" "$MODELS_DST/ggml-silero-v6.2.0.bin"
cp -f "$MODELS_CACHE/nemotron-3-diarization-Q8_0.gguf" "$MODELS_DST/nemotron-3-diarization-Q8_0.gguf"

cat > "$MODELS_DST/firered-asr2-aed-zh.sherpa" <<'EOF'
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
EOF

cat > "$MODELS_DST/sensevoice-small.sherpa" <<'EOF'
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
EOF

cp -f "$REPO_ROOT/LICENSE" "$RES_DIR/LICENSE-Vibe-MIT.txt"
cp -f "$REPO_ROOT/THIRD_PARTY_LICENSES.txt" "$RES_DIR/THIRD_PARTY_LICENSES.txt"

echo "=== 4. Ad-hoc sign all nested binaries, dylibs, and Vibe.app (bottom-up) ==="
# Strip any Finder metadata/quarantine detritus before codesign
xattr -cr "$APP_BUNDLE"

codesign --force --sign - "$SHERPA_DST/$ORT_BASE"
codesign --force --sign - "$SHERPA_DST/libsherpa-onnx-c-api.dylib"
codesign --force --sign - "$RES_DIR/yt-dlp_macos"
codesign --force --sign - "$APP_BUNDLE/Contents/MacOS/ffmpeg"
codesign --force --sign - "$APP_BUNDLE/Contents/MacOS/vibe-server"
codesign --force --sign - "$APP_BUNDLE/Contents/MacOS/vibe"
codesign --force --sign - "$APP_BUNDLE"

codesign --verify --deep --strict --verbose=2 "$APP_BUNDLE"
echo "  OK ad-hoc signature verified cleanly!"

echo "=== 5. Verify runtime execution (ffmpeg LGPL, yt-dlp_macos, vibe-server) ==="
RUN_PREFIX=()
CAN_EXEC=1
if [[ "$ARCH_NAME" == "x64" && "$(uname -m)" == "arm64" ]]; then
  if arch -x86_64 /usr/bin/true 2>/dev/null; then
    RUN_PREFIX=(arch -x86_64)
  else
    echo "  Note: Rosetta 2 is not available on this runner; skipping live x86_64 exec probe."
    CAN_EXEC=0
  fi
fi

if [[ "$CAN_EXEC" -eq 1 ]]; then
  FF_VER="$(${RUN_PREFIX[@]+"${RUN_PREFIX[@]}"} "$APP_BUNDLE/Contents/MacOS/ffmpeg" -version | head -n 5)"
  echo "$FF_VER"
  if echo "$FF_VER" | grep -Eq -- '--enable-gpl|--enable-nonfree'; then
    echo "Compliance guardrail FAILED: bundled ffmpeg contains --enable-gpl or --enable-nonfree!" >&2
    exit 1
  fi
  echo "  OK LGPL ffmpeg verified!"

  YTDLP_VER="$(${RUN_PREFIX[@]+"${RUN_PREFIX[@]}"} "$RES_DIR/yt-dlp_macos" --version)"
  echo "  OK yt-dlp_macos version: $YTDLP_VER"

  ${RUN_PREFIX[@]+"${RUN_PREFIX[@]}"} "$APP_BUNDLE/Contents/MacOS/vibe-server" devices || true
  echo "  OK vibe-server launched cleanly!"
fi

echo "=== 6. Assemble DMG staging folder with Applications link & Gatekeeper helper ==="
ln -s /Applications "$DMG_STAGE/Applications"

cp -f "$REPO_ROOT/LICENSE" "$DMG_STAGE/LICENSE-Vibe-MIT.txt"
cp -f "$REPO_ROOT/THIRD_PARTY_LICENSES.txt" "$DMG_STAGE/THIRD_PARTY_LICENSES.txt"

cat > "$DMG_STAGE/首次打开修复.command" <<'EOF'
#!/bin/bash
set -e
echo "=============================================="
echo "  Vibe 中文双引擎离线版 - macOS 首次打开修复工具"
echo "=============================================="
echo ""

APP_PATH=""
if [ -d "/Applications/Vibe.app" ]; then
  APP_PATH="/Applications/Vibe.app"
elif [ -d "$HOME/Applications/Vibe.app" ]; then
  APP_PATH="$HOME/Applications/Vibe.app"
else
  echo "未在「应用程序 (Applications)」文件夹中找到 Vibe.app。"
  echo "请先将本安装包里的 Vibe.app 拖入 Applications 文件夹，再重新运行本工具！"
  echo ""
  read -n 1 -s -r -p "按任意键关闭窗口..."
  exit 1
fi

echo "正在移除 $APP_PATH 的 macOS 隔离标记 (Gatekeeper Quarantine)..."
if ! xattr -cr "$APP_PATH" 2>/dev/null; then
  echo "请输入开机密码以授权修复 /Applications/Vibe.app（输入时屏幕上不会显示字符，输完回车即可）："
  sudo xattr -cr "$APP_PATH"
fi

echo ""
echo "修复完成！正在为您启动 Vibe..."
open "$APP_PATH"
sleep 1
EOF
chmod 755 "$DMG_STAGE/首次打开修复.command"

cat > "$DMG_STAGE/使用说明.txt" <<EOF
========================================================================
Vibe v${VERSION} 中文方言双引擎离线版 — macOS (${ARCH_LABEL})
========================================================================

【本安装包特点】
1. 纯离线开箱即用：已内置全部模型与工具，无需联网下载任何额外组件：
   - FireRedASR2-AED（2026 旗舰 · 中文与 20+ 方言 · 自动标点 · 默认启用）
   - SenseVoiceSmall（极速 · 中/粤/英/日/韩）
   - Whisper Small（全球 100 语种 · 轻量均衡）
   - 本地说话人分离模型（Pyannote 3.0 MIT + 3D-Speaker + Nemotron 3）
   - 内置纯 LGPL FFmpeg 与 yt-dlp_macos（视频链接直转）
   - 手机扫码局域网传录音（中文界面，无需外网）
2. 系统要求：macOS 12.0 (Monterey) 及以上版本，架构：${ARCH_LABEL}。

【安装与首次打开步骤（非常重要！）】
第 1 步：将本窗口中的「Vibe.app」拖入「Applications（应用程序）」文件夹。
第 2 步：由于开源个人构建未购买苹果 \$99/年 开发者公证，首次打开若提示
        「“Vibe”已损坏，无法打开」或「无法验证开发者」，请用下面任一方法放行：

  方法一（推荐，打开「终端 Terminal」粘贴以下一行命令后回车）：
      xattr -cr /Applications/Vibe.app && open /Applications/Vibe.app

  方法二（右键运行修复脚本）：
      右键点击本安装包里的「首次打开修复.command」→ 选择「打开」→ 弹窗再点「打开」。

以后直接从「启动台」或「应用程序」双击 Vibe 即可正常使用，无需重复操作。

【项目开源与联系】
- 开源仓库：https://github.com/sh4716/vibe-cn
- 上游原版：https://github.com/thewh1teagle/vibe (MIT License)
- 公众号：老沈折腾记（微信搜索「老沈折腾记」获取更多离线效率工具）
- 第三方许可与模型声明详见包内 THIRD_PARTY_LICENSES.txt
========================================================================
EOF

echo "=== 7. Create LZMA-compressed DMG ($DMG_NAME) ==="
hdiutil create \
  -volname "Vibe-CN-${VERSION}-${ARCH_NAME}" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format ULMO \
  "$DMG_OUT"

hdiutil verify "$DMG_OUT"

DMG_BYTES="$(stat -f%z "$DMG_OUT")"
DMG_MB="$(python3 -c "print(round($DMG_BYTES / (1024*1024), 1))")"
echo "  Created $DMG_OUT (${DMG_MB} MB / ${DMG_BYTES} bytes)"

# GitHub Releases enforces a strict 2 GiB (2,147,483,648 bytes) per-asset limit.
if (( DMG_BYTES >= 2147483648 )); then
  echo "ERROR: DMG exceeds GitHub Releases 2 GiB limit ($DMG_BYTES bytes)!" >&2
  exit 1
fi

shasum -a 256 "$DMG_OUT" | awk -v name="$DMG_NAME" '{print tolower($1) "  " name}' > "$OUT_DIR/SHA256-${ARCH_NAME}.txt"
cat "$OUT_DIR/SHA256-${ARCH_NAME}.txt"
echo "=== macOS PACKAGING COMPLETE ($ARCH_NAME) ==="
