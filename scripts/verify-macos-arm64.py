#!/usr/bin/env python3
"""Drive Vibe-CN on a real Apple Silicon Mac via its embedded W3C WebDriver server,
run real Chinese offline transcription with speaker diarization, verify UI state,
and capture publication-grade macOS screenshots for every core screen.
"""

from __future__ import annotations

import base64
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

PORT = int(os.environ.get("TAURI_WEBDRIVER_PORT", "4445"))
BASE = f"http://127.0.0.1:{PORT}"
ELEMENT_KEY = "element-6066-11e4-a52e-4f735466cecf"


def wd_call(method: str, path: str, body: dict | None = None, timeout: int = 60):
    data = None if body is None else json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        BASE + path,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read()
            return json.loads(raw or b"{}").get("value")
    except urllib.error.HTTPError as err:
        detail = err.read().decode("utf-8", errors="replace")
        raise RuntimeError(f"WebDriver {method} {path} -> {err.code}: {detail}") from err


def wait_for_webdriver(timeout_sec: int = 60) -> str:
    deadline = time.time() + timeout_sec
    last_err = None
    while time.time() < deadline:
        try:
            wd_call("GET", "/status", timeout=5)
            val = wd_call("POST", "/session", {"capabilities": {"alwaysMatch": {}}})
            return val["sessionId"]
        except Exception as err:  # noqa: BLE001
            last_err = err
            time.sleep(0.5)
    raise RuntimeError(f"Timed out waiting for WebDriver on {BASE}: {last_err}")


def js(sid: str, script: str, *args):
    return wd_call("POST", f"/session/{sid}/execute/sync", {"script": script, "args": list(args)})


def wait_js(sid: str, predicate_js: str, timeout_sec: float = 30.0, poll: float = 0.5):
    deadline = time.time() + timeout_sec
    while time.time() < deadline:
        try:
            res = js(sid, predicate_js)
            if res:
                return res
        except Exception:  # noqa: BLE001
            pass
        time.sleep(poll)
    return None


def find_macos_window_id(owner_substrings: tuple[str, ...]) -> int | None:
    """Use CoreGraphics via python/swift or JXA to find the CGWindowNumber of the Vibe window."""
    swift_code = r'''
import CoreGraphics
import Foundation
let opts: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
if let list = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] {
    for w in list {
        let owner = (w[kCGWindowOwnerName as String] as? String) ?? ""
        let layer = (w[kCGWindowLayer as String] as? Int) ?? -1
        let bounds = (w[kCGWindowBounds as String] as? [String: Any]) ?? [:]
        let width = (bounds["Width"] as? Double) ?? 0
        let height = (bounds["Height"] as? Double) ?? 0
        if layer == 0 && width >= 600 && height >= 400 && owner.lowercased().contains("vibe") {
            if let num = w[kCGWindowNumber as String] as? Int {
                print(num)
                exit(0)
            }
        }
    }
}
'''
    try:
        out = subprocess.check_output(["swift", "-e", swift_code], text=True, timeout=15).strip()
        if out.isdigit():
            return int(out)
    except Exception as err:  # noqa: BLE001
        print(f"  [warn] could not query CGWindowID via swift: {err}", flush=True)
    return None


def capture_shot(sid: str, out_dir: Path, name: str, try_native: bool = True) -> dict:
    """Capture both crisp WKWebView screenshot (always works without TCC) and native macOS window capture."""
    web_path = out_dir / f"{name}.png"
    b64 = wd_call("GET", f"/session/{sid}/screenshot")
    raw = base64.b64decode(b64)
    web_path.write_bytes(raw)
    info = {"name": name, "webview_png": str(web_path), "webview_bytes": len(raw)}
    print(f"  [shot] {web_path.name} ({len(raw) // 1024} KB)", flush=True)

    if try_native:
        native_dir = out_dir / "native-macos"
        native_dir.mkdir(parents=True, exist_ok=True)
        native_path = native_dir / f"{name}.png"
        wid = find_macos_window_id(("vibe",))
        cmd = ["screencapture", "-x", "-l", str(wid), str(native_path)] if wid else ["screencapture", "-x", str(native_path)]
        res = subprocess.run(cmd, capture_output=True, text=True)
        if res.returncode == 0 and native_path.is_file() and native_path.stat().st_size > 2000:
            info["native_png"] = str(native_path)
            info["native_bytes"] = native_path.stat().st_size
            info["window_id"] = wid
            print(f"  [native-shot] native-macos/{native_path.name} ({info['native_bytes'] // 1024} KB, wid={wid})", flush=True)
    return info


def main() -> int:
    if len(sys.argv) < 3:
        print("Usage: verify-macos-arm64.py <demo_audio_path> <output_dir>", file=sys.stderr)
        return 2

    demo_audio = str(Path(sys.argv[1]).resolve())
    out_dir = Path(sys.argv[2]).resolve()
    out_dir.mkdir(parents=True, exist_ok=True)

    print(f"=== Connecting to WebDriver at {BASE} ===", flush=True)
    sid = wait_for_webdriver(timeout_sec=60)
    print(f"  Connected session: {sid}", flush=True)

    # Pick main window handle
    handles = wd_call("GET", f"/session/{sid}/window/handles")
    main_handle = None
    for h in handles:
        wd_call("POST", f"/session/{sid}/window", {"handle": h})
        url = wd_call("GET", f"/session/{sid}/url")
        print(f"  Window handle={h} url={url}", flush=True)
        if "indicator" not in url and "meeting-prompt" not in url:
            main_handle = h
            break
    if main_handle:
        wd_call("POST", f"/session/{sid}/window", {"handle": main_handle})

    # Resize to clean publication layout (1080x740)
    try:
        wd_call("POST", f"/session/{sid}/window/rect", {"width": 1080, "height": 740, "x": 120, "y": 60})
    except Exception as err:  # noqa: BLE001
        print(f"  [warn] window/rect failed ({err}), trying Tauri window API", flush=True)
    js(
        sid,
        """
        try {
          const w = window.__TAURI__?.window?.getCurrentWindow?.();
          if (w && window.__TAURI__?.dpi?.LogicalSize) {
            w.setSize(new window.__TAURI__.dpi.LogicalSize(1080, 740));
          }
        } catch (e) {}
        """,
    )
    time.sleep(2.5)

    # Wait for Chinese UI hydration
    ready = wait_js(
        sid,
        """
        const txt = document.body?.innerText || '';
        return txt.includes('拖入') || txt.includes('选择') || txt.includes('录音') || txt.includes('最近');
        """,
        timeout_sec=25,
    )
    body_preview = js(sid, "return (document.body?.innerText || '').slice(0, 400)")
    print(f"  Main UI ready={ready}, preview:\n{body_preview}\n", flush=True)

    report: dict = {
        "main_ui_ready": bool(ready),
        "shots": [],
        "checks": {},
    }

    # 1. Main Home Screen
    print("=== Shot 1: Main Home Screen ===", flush=True)
    report["shots"].append(capture_shot(sid, out_dir, "01-macos-arm64-主界面"))

    # 2. Trigger REAL offline Chinese transcription with speaker diarization!
    print(f"=== Triggering real Chinese FireRedASR2 + Pyannote 3.0 transcription: {demo_audio} ===", flush=True)
    emit_res = js(
        sid,
        """
        const path = arguments[0];
        if (window.__TAURI__?.event?.emit) {
          window.__TAURI__.event.emit('tauri://drag-drop', { paths: [path] });
          return 'emitted-via-tauri-event';
        }
        if (window.__TAURI_INTERNALS__?.invoke) {
          window.__TAURI_INTERNALS__.invoke('plugin:event|emit', {
            event: 'tauri://drag-drop',
            payload: { paths: [path] }
          });
          return 'emitted-via-internals';
        }
        return 'no-tauri-event-api';
        """,
        demo_audio,
    )
    print(f"  Drag-drop emit result: {emit_res}", flush=True)
    report["checks"]["drag_drop_emit"] = emit_res

    # Capture mid-transcription screenshot once active progress UI (aurora shimmer / stage text) appears
    wait_js(
        sid,
        """
        const txt = document.body?.innerText || '';
        return txt.includes('正在准备') || txt.includes('正在识别') || txt.includes('正在转录') || txt.includes('正在开始');
        """,
        timeout_sec=15,
        poll=0.3,
    )
    time.sleep(0.6)
    report["shots"].append(capture_shot(sid, out_dir, "02-macos-arm64-转换进行中"))

    # Wait up to 180s for REAL transcription completion (actual spoken phrases not in filename + no active progress + Export enabled)
    print("  Waiting for FireRedASR2 + Pyannote 3.0 diarization to complete...", flush=True)
    finished = wait_js(
        sid,
        """
        const txt = document.body?.innerText || '';
        const hasSpokenTranscript = (
          txt.includes('小红书') ||
          txt.includes('方言') ||
          txt.includes('离线') ||
          txt.includes('方便') ||
          txt.includes('字幕') ||
          txt.includes('纪要') ||
          txt.includes('说话人 1') ||
          txt.includes('说话人1')
        );
        const stillWorking = (
          txt.includes('进行中') ||
          txt.includes('排队中') ||
          txt.includes('加载中') ||
          txt.includes('正在准备') ||
          txt.includes('正在加载') ||
          txt.includes('正在识别说话人') ||
          txt.includes('正在分离说话人') ||
          txt.includes('正在开始转录') ||
          txt.includes('正在转录') ||
          txt.includes('正在转写')
        );
        const exportBtn = Array.from(document.querySelectorAll('button')).find(b => (b.innerText || '').includes('导出'));
        const exportReady = Boolean(exportBtn && !exportBtn.disabled);
        return hasSpokenTranscript && !stillWorking && exportReady;
        """,
        timeout_sec=180,
        poll=1.0,
    )
    time.sleep(1.5)
    transcript_text = js(sid, "return (document.body?.innerText || '').slice(0, 2000)")
    print(f"  Transcription finished={finished}\n  Visible text:\n{transcript_text}\n", flush=True)
    report["checks"]["transcription_finished"] = bool(finished)
    report["checks"]["transcript_preview"] = transcript_text

    # 3. Completed Transcription Result Screen
    print("=== Shot 3: Completed Transcription Result (with Speaker Diarization) ===", flush=True)
    report["shots"].append(capture_shot(sid, out_dir, "03-macos-arm64-转换结果与说话人分离"))

    # 4. Settings -> Models
    print("=== Shot 4: Settings -> Models ===", flush=True)
    js(sid, "window.dispatchEvent(new CustomEvent('vibe:open-settings', { detail: { scrollTo: 'models' } }));")
    time.sleep(1.2)
    models_text = js(sid, "return (document.body?.innerText || '').slice(0, 1200)")
    report["checks"]["settings_models_has_firered"] = "FireRedASR2" in (models_text or "")
    report["checks"]["settings_models_has_mirror"] = "hf-mirror" in (models_text or "") or "镜像" in (models_text or "")
    report["shots"].append(capture_shot(sid, out_dir, "04-macos-arm64-设置-模型管理"))

    # 5. Open Model Dropdown to visually show all 3 bundled offline models
    print("=== Shot 5: Settings -> Models Dropdown Expanded ===", flush=True)
    dropdown_opened = False
    try:
        # Use genuine WebDriver element click (Radix Select listens for pointerdown / click / Enter)
        elems = wd_call("POST", f"/session/{sid}/elements", {"using": "css selector", "value": 'button[role="combobox"]'}) or []
        for elem in elems:
            eid = elem.get(ELEMENT_KEY)
            if not eid:
                continue
            txt = wd_call("GET", f"/session/{sid}/element/{eid}/text") or ""
            if any(k in txt for k in ("FireRedASR2", "Whisper", "SenseVoice", "选择模型")):
                wd_call("POST", f"/session/{sid}/element/{eid}/click", {})
                dropdown_opened = True
                break
    except Exception as err:  # noqa: BLE001
        print(f"  [warn] WebDriver combobox click failed: {err}", flush=True)

    time.sleep(0.6)
    dropdown_items = js(
        sid,
        "return Array.from(document.querySelectorAll('[role=\"option\"]')).map(el => el.innerText.trim());",
    ) or []
    if not dropdown_items:
        js(
            sid,
            """
            const triggers = Array.from(document.querySelectorAll('button[role="combobox"]'));
            const target = triggers.find(b => /FireRedASR2|Whisper|SenseVoice/.test(b.innerText || '')) || triggers[0];
            if (target) {
              target.focus();
              target.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, button: 0, pointerType: 'mouse' }));
              target.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', code: 'Enter', bubbles: true }));
              target.click();
            }
            """,
        )
        time.sleep(0.8)
        dropdown_items = js(
            sid,
            "return Array.from(document.querySelectorAll('[role=\"option\"]')).map(el => el.innerText.trim());",
        ) or []

    print(f"  Bundled model options visible (opened={dropdown_opened}): {dropdown_items}", flush=True)
    report["checks"]["dropdown_models"] = dropdown_items
    if dropdown_items:
        report["shots"].append(capture_shot(sid, out_dir, "05-macos-arm64-设置-三模型切换"))
        js(sid, "document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));")
        time.sleep(0.4)

    # 5b. Settings -> Transcription (sidebar label in zh-CN is "转录")
    print("=== Shot 5b: Settings -> Transcription ===", flush=True)
    clicked_tr = js(
        sid,
        """
        const navBtns = Array.from(document.querySelectorAll('nav button'));
        const tr = navBtns.find(b => {
          const t = (b.innerText || '').trim();
          return t === '转录' || t.includes('转录') || t.includes('转写') || t.includes('Transcription');
        });
        if (tr) { tr.click(); return tr.innerText.trim(); }
        return null;
        """,
    )
    time.sleep(1.0)
    report["checks"]["settings_transcription_tab"] = clicked_tr
    report["shots"].append(capture_shot(sid, out_dir, "09-macos-arm64-设置-转录与说话人分离"))

    # 6. Settings -> General
    print("=== Shot 6: Settings -> General ===", flush=True)
    js(
        sid,
        """
        const navBtns = Array.from(document.querySelectorAll('nav button'));
        const gen = navBtns.find(b => (b.innerText || '').includes('通用') || (b.innerText || '').includes('General'));
        if (gen) gen.click();
        """,
    )
    time.sleep(1.0)
    report["shots"].append(capture_shot(sid, out_dir, "06-macos-arm64-设置-通用"))

    # 7. Settings -> Support Dialog (WeChat QR 「老沈折腾记」)
    print("=== Shot 7: Settings -> WeChat Official Account Dialog ===", flush=True)
    clicked_support = js(
        sid,
        """
        const btns = Array.from(document.querySelectorAll('button'));
        const support = btns.find(b => (b.innerText || '').includes('支持') || (b.innerText || '').includes('老沈') || (b.innerText || '').includes('Support'));
        if (support) { support.click(); return support.innerText; }
        return null;
        """,
    )
    time.sleep(0.8)
    if clicked_support:
        report["checks"]["support_dialog_opened"] = clicked_support
        report["shots"].append(capture_shot(sid, out_dir, "07-macos-arm64-老沈折腾记弹窗"))
        js(sid, "document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));")
        time.sleep(0.5)

    # 8. Settings -> Phone LAN QR
    print("=== Shot 8: Settings -> Phone LAN Handoff ===", flush=True)
    js(
        sid,
        """
        const navBtns = Array.from(document.querySelectorAll('nav button'));
        const phone = navBtns.find(b => (b.innerText || '').includes('手机') || (b.innerText || '').includes('Phone'));
        if (phone) phone.click();
        """,
    )
    time.sleep(1.0)
    # Turn on Phone LAN switch if currently off
    js(
        sid,
        """
        const sw = document.querySelector('button[role="switch"]');
        if (sw && sw.getAttribute('aria-checked') !== 'true') sw.click();
        """,
    )
    qr_ready = wait_js(
        sid,
        """
        const txt = document.body?.innerText || '';
        const hasUrl = /http:\\/\\/[0-9.]+:[0-9]+/.test(txt);
        const hasQrSvg = Array.from(document.querySelectorAll('svg')).some(s => {
          const r = s.getBoundingClientRect();
          return r.width >= 120 && r.height >= 120;
        });
        return hasUrl || hasQrSvg;
        """,
        timeout_sec=12,
        poll=0.5,
    )
    time.sleep(1.0)
    report["checks"]["phone_lan_qr_ready"] = bool(qr_ready)
    report["shots"].append(capture_shot(sid, out_dir, "08-macos-arm64-设置-手机局域网扫码"))

    # Verify zero CSP violations
    csp = js(sid, "return window.__cspViolations ?? []")
    report["checks"]["csp_violations"] = csp
    print(f"=== CSP violations: {csp} ===", flush=True)

    (out_dir / "ui-verify-report.json").write_text(
        json.dumps(report, ensure_ascii=False, indent=2),
        encoding="utf-8",
    )

    try:
        wd_call("DELETE", f"/session/{sid}")
    except Exception:  # noqa: BLE001
        pass

    return 0 if report["main_ui_ready"] else 1


if __name__ == "__main__":
    raise SystemExit(main())
