<p align="center">
  <img width="96px" alt="Vibe-CN logo" src="./design/logo.png" />
</p>

<h1 align="center">Vibe-CN · 中文方言双引擎离线转写便携版</h1>

<p align="center">
  <strong>基于 <a href="https://github.com/thewh1teagle/vibe">thewh1teagle/vibe</a> v3.4.0 深度中文化与本地化重构的 Windows &amp; macOS 离线音视频转文字工具</strong>
</p>

<p align="center">
  简体中文默认 · 双引擎（sherpa-onnx + whisper.cpp）· 20+ 中国方言 · 离线说话人分离 · 局域网中文手机扫码传录音 · 内置 yt-dlp · 纯离线开箱即用
</p>

<p align="center">
  <a href="./README.en.md">Upstream English README</a> ·
  <a href="#界面预览">界面预览</a> ·
  <a href="#核心增强对比">功能对比</a> ·
  <a href="#内置模型与引擎">模型说明</a> ·
  <a href="#从源码构建与打包">从源码构建</a> ·
  <a href="#开源协议与致谢">开源致谢</a>
</p>

---

## 界面预览

### 1. 中文方言离线转写 + 多人说话人分离（FireRedASR2-AED + Pyannote 3.0 + 3D-Speaker）
<p align="center">
  <img width="760" alt="中文转写与多人说话人分离效果" src="./design/screenshots/preview-diarization.png" />
</p>

### 2. 双引擎三大内置模型一键切换 + 国内镜像源（hf-mirror.com）
<p align="center">
  <img width="760" alt="内置模型切换与国内镜像设置" src="./design/screenshots/preview-models.png" />
</p>

### 3. 内置 `yt-dlp`，直接粘贴 B 站等视频链接离线转文字
<p align="center">
  <img width="760" alt="粘贴 B 站链接直接离线转写" src="./design/screenshots/preview-link-ytdlp.png" />
</p>

### 4. 局域网纯中文手机扫码传录音（同 Wi-Fi 秒开，零外网中继）
<table>
  <tr>
    <td align="center" width="66%">
      <img alt="电脑端局域网配对二维码" src="./design/screenshots/preview-phone-pair.png" /><br />
      <sub>电脑端开启局域网接收并生成二维码</sub>
    </td>
    <td align="center" width="34%">
      <img alt="手机端局域网中文网页实拍" src="./design/screenshots/preview-phone-mobile.jpg" /><br />
      <sub>手机扫码即开纯中文网页，零外网流量</sub>
    </td>
  </tr>
</table>

---

## 为什么要做 Vibe-CN？

原版 [Vibe](https://github.com/thewh1teagle/vibe) 是一款界面优雅、交互出色的跨平台离线转写桌面应用，但国内用户直接上手通常会遇到几个痛点：
- 仅支持 Whisper / GGUF，对**中国各地方言、快节奏通话录音**识别率较弱；
- 首次启动需要连接海外 HuggingFace 下载模型、连接 GitHub 下载 `yt-dlp`；
- 手机扫码传录音跳转到海外英文 GitHub Pages 并依赖海外 `iroh.network` 中继，国内基本无法连通；
- Whisper 输出中文时经常夹杂繁体字，且默认安装会写入系统盘 `AppData`。

**Vibe-CN** 在完整保留原版全部功能（批量转写、实时预览、音视频/链接/麦克风/系统内录、SRT/VTT/TXT/PDF/DOCX/JSON 导出、Ollama 本地 AI 摘要、全局听写、HTTP API）的基础上，针对中文与国内离线使用场景做了全面重构。

---

## 核心增强对比

| 能力 | 原版 Vibe v3.4.0 | Vibe-CN 便携增强版 |
|---|---|---|
| **离线推理引擎** | 仅 `whisper.cpp` / GGUF | **`sherpa-onnx` C-API + `whisper.cpp` 双引擎并存**，零 Python 依赖 |
| **中文与方言识别** | 依赖 Whisper（方言易幻觉/重复） | 默认内置 **FireRedASR2-AED（2026 小红书开源）** + CT-Transformer 离线标点，支持普通话及 20+ 中国方言；另内置 **SenseVoiceSmall** 与 **Whisper Small** |
| **离线说话人分离** | 仅 Whisper 引擎支持（Nemotron） | **全引擎支持**：`sherpa-onnx` 引擎集成 **Pyannote 3.0（MIT）+ 阿里 3D-Speaker CAM++ 中文声纹**，快节奏双人/多人通话按说话人轮次拆段并标注 `说话人 1 / 说话人 2` |
| **手机扫码传录音** | 跳转海外英文 GitHub Pages + 海外中继 | **彻底重构为本地局域网 HTTP 服务 + 内置纯中文手机网页**，同 Wi-Fi 秒开，零外网流量，自动避开代理 TUN 虚拟网卡并兼容微信扫码提示 |
| **视频链接转写** | 首次需连 GitHub 下载 `yt-dlp` | **便携包直接内置 `yt-dlp.exe`**，粘贴 B 站、微博、播客、YouTube 等链接开箱即用 |
| **简繁与中文界面** | 易输出繁体中文、部分未汉化 | 823 项完整简体中文界面；默认开启 **OpenCC 强制输出简体中文**（自动识别模式下不误改日文汉字） |
| **模型镜像与离线包** | 直连 HuggingFace、写 `AppData` | 默认 **`hf-mirror.com` 国内镜像优先**（失败自动回退并校验 SHA-256）；支持 **Windows 绿色便携版**（`portable.flag` 就地存储）与 **macOS Apple Silicon / Intel 离线 `.dmg`**（只读内置模型 + 可写用户目录，兼容 App Translocation）；禁用上游自动更新、默认关闭遥测 |

---

## 支持平台与安装说明

> 本仓库仅保存**源代码与打包脚本**，不包含数 GB 的二进制模型权重与编译产物。开箱即用的离线整合包请前往 [Releases](https://github.com/sh4716/vibe-cn/releases) 或配套网盘获取。

- **Windows 10 / 11（x64）**：下载自解压 `.exe` 或 `.zip` 便携包，解压到任意目录，双击 `Vibe.exe` 即用（配置、记录与模型均保存在当前目录）。
- **macOS 12.0+（Apple Silicon M1–M4 / Intel x86_64）**：
  - M 系列芯片下载 `Vibe-3.4.0-zh-CN-DualEngine-macOS-arm64.dmg`（Whisper 引擎支持 Metal GPU 加速）；
  - Intel 芯片下载 `Vibe-3.4.0-zh-CN-DualEngine-macOS-x64.dmg`。
  - 打开 `.dmg` 将 `Vibe.app` 拖入 `Applications（应用程序）`。因个人开源构建未购买苹果开发者公证，首次打开若提示「已损坏」或「无法验证开发者」，在「终端」执行一行命令即可放行（也可右键运行包内 `首次打开修复.command`）：
    ```bash
    xattr -cr /Applications/Vibe.app && open /Applications/Vibe.app
    ```

---

## 内置模型与引擎

便携整合包预置以下离线组件（均可在「设置 → 模型」一键切换，亦可通过内置国内镜像按需扩展 Whisper Large v3 Turbo / BELLE-2 Large v3 等模型）：

1. **FireRedASR2-AED（默认主力 · 2026 小红书开源，Apache-2.0）**
   - 覆盖普通话、川渝/粤/吴/东北/河南/闽南等 20+ 中国方言口音及中英混说；
   - 搭配 `silero_vad.onnx` + `CT-Transformer` 离线标点 + `Pyannote 3.0 / 3D-Speaker CAM++` 说话人分离；
   - 不挑显卡，普通 4 核 CPU 即可稳定运行。
2. **SenseVoiceSmall（极速轻量 · 阿里通义开源，Apache-2.0）**
   - 228 MB，纯 CPU 极速出稿，支持中 / 粤 / 英 / 日 / 韩，自带标点与数字规整（ITN），同样支持离线说话人分离。
3. **Whisper Small（全球 100 语种 · OpenAI，MIT）**
   - 466 MB，支持 Vulkan GPU 加速、约 100 种语言及翻译为英文，内置 `ggml-silero-v6.2.0.bin` 与 `nemotron-3-diarization-Q8_0.gguf`。

---

## 局域网中文手机端传录音

1. 在电脑端打开「设置 → 手机」，开启 **「开启手机局域网接收」**（首次弹出 Windows 防火墙提示请勾选「专用网络」并允许）。
2. 确保手机与电脑处于**同一 Wi-Fi**，用手机相机或浏览器扫描二维码，即刻打开内置中文网页（`http://<电脑局域网IP>:17865`）。
3. 选择手机通话录音（`.m4a` / `.amr`）、语音备忘录或音视频文件，点击上传即可调用电脑离线引擎实时流式回传带时间戳与说话人标签的文字，支持一键复制与导出 TXT，同时自动保存到电脑端 Vibe 的「最近记录」。

---

## 关键代码目录说明

- [desktop/src-tauri/src/sherpa.rs](desktop/src-tauri/src/sherpa.rs)：原生 `sherpa-onnx` v2.0.3 C-API 动态库封装（FireRedASR2 / SenseVoice / Silero VAD / CT-Transformer 标点 / Pyannote 3.0 + 3D-Speaker 离线说话人分离）
- [desktop/src-tauri/src/handoff/lan.rs](desktop/src-tauri/src/handoff/lan.rs) & [phone_ui.html](desktop/src-tauri/src/handoff/phone_ui.html)：内嵌局域网 HTTP 接收服务与自包含纯中文手机端页面
- [desktop/src-tauri/src/portable.rs](desktop/src-tauri/src/portable.rs)：Windows 绿色便携模式路径重定向、显卡探测与首启自动选模
- [desktop/src-tauri/src/zh_convert.rs](desktop/src-tauri/src/zh_convert.rs) & `zh_data/`：内置 OpenCC 词典繁转简与日语保护
- [desktop/src-tauri/src/cmd/download.rs](desktop/src-tauri/src/cmd/download.rs)：国内 HuggingFace 镜像自动重写、失败回退与 SHA-256 校验
- [desktop/src-tauri/src/cmd/ytdlp.rs](desktop/src-tauri/src/cmd/ytdlp.rs)：便携目录内置 `yt-dlp.exe` 探测与调用
- [i18n/desktop/zh-CN.json](i18n/desktop/zh-CN.json)：完整简体中文语言包
- [scripts/package-cn-portable.ps1](scripts/package-cn-portable.ps1)：Windows x64 双引擎便携版自解压 `.exe` / `.zip` 自动化打包脚本
- [scripts/package-macos-cn.sh](scripts/package-macos-cn.sh) & [.github/workflows/build-macos-cn.yml](.github/workflows/build-macos-cn.yml)：macOS（Apple Silicon + Intel）纯 LGPL FFmpeg 编译、动态库 `@loader_path` 修复、ad-hoc 签名、实机推理冒烟测试与 LZMA `.dmg` 自动化打包流水线

---

## 从源码构建与打包

### 环境要求（Windows x64）
- Node.js 20+ 与 `pnpm`
- Rust 工具链（MSVC `x86_64-pc-windows-msvc`）与 Visual Studio C++ Build Tools
- 7-Zip（仅打包自解压 `.exe` / `.zip` 时需要）

### 1. 运行测试
```powershell
# 前端类型检查与单元测试
cd desktop
pnpm install
pnpm i18n:generate
pnpm exec tsc --noEmit
pnpm test -- --run

# Rust 后端单元测试（含 sherpa C-ABI 布局、局域网服务、繁简转换、镜像回退等）
cd src-tauri
cargo test
```

### 2. 构建正式版 `vibe.exe`
> 注意：请务必使用 `pnpm tauri build --no-bundle`（而不是单独 `cargo build --release`），以确保前端静态资源正确内嵌进 `vibe.exe`。

```powershell
cd desktop
pnpm tauri build --no-bundle
```

产物位于 `target\release\vibe.exe`。

### 3. 组装便携整合包
将所需的 sidecar（`vibe-server.exe`、`ffmpeg.exe`）、`yt-dlp.exe`、`sherpa-onnx` v2.0.3 DLL 及离线模型文件放入本地缓存目录后，执行：

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\package-cn-portable.ps1 -ModelsCache "D:\path\to\models-cache" -OutDir ".\dist"
```

---

## 开源协议与致谢

本项目遵循上游 [MIT License](./LICENSE)。感谢以下优秀开源项目与模型团队：

- **上游桌面应用**：[thewh1teagle/vibe](https://github.com/thewh1teagle/vibe)（MIT）
- **离线推理引擎**：[k2-fsa/sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx)（Apache-2.0）、[ggml-org/whisper.cpp](https://github.com/ggml-org/whisper.cpp)（MIT）
- **语音识别模型**：小红书 [FireRedASR2-AED](https://github.com/FireRedTeam/FireRedASR2S)（Apache-2.0）、阿里通义 [SenseVoiceSmall](https://github.com/FunAudioLLM/SenseVoice)（FunASR Model License v1.1）、OpenAI [Whisper](https://github.com/openai/whisper)（MIT）
- **说话人分离、VAD 与标点**：CNRS / pyannote [pyannote-segmentation-3.0](https://huggingface.co/pyannote/segmentation-3.0)（MIT）、阿里 [3D-Speaker CAM++](https://github.com/modelscope/3D-Speaker)（Apache-2.0）、FunASR CT-Transformer（Apache-2.0）、Silero VAD（MIT）、NVIDIA Nemotron Diarization（OpenMDW-1.1）
- **工具与词典**：[OpenCC](https://github.com/BYVoid/OpenCC)（Apache-2.0）、[yt-dlp](https://github.com/yt-dlp/yt-dlp)（Unlicense）、[FFmpeg](https://ffmpeg.org/)（BtbN LGPL 构建，LGPL-3.0）
- 完整第三方协议清单见 [THIRD_PARTY_LICENSES.txt](./THIRD_PARTY_LICENSES.txt)。

---

## 关注更新与更多离线工具

Vibe-CN 中文方言便携版由微信公众号 **「老沈折腾记」** 基于 MIT 开源项目 `thewh1teagle/vibe` 持续本地化维护。欢迎微信扫码关注，获取后续版本更新、完整教程与更多精选离线本地工具：

<p align="center">
  <img width="200px" alt="老沈折腾记公众号二维码" src="./design/wechat-qr.jpg" />
</p>

