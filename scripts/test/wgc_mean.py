# 用 Windows Graphics Capture 截一帧，画面不能是黑的（CI 里遮罩开着时跑）
import sys, threading, os
sys.stdout.reconfigure(encoding="utf-8")
from windows_capture import WindowsCapture

cap = WindowsCapture(cursor_capture=False, draw_border=None, monitor_index=1, window_name=None)


@cap.event
def on_frame_arrived(frame, control):
    m = float(frame.frame_buffer[:, :, :3].mean())
    print(f"WGC 平均亮度 {m:.1f}", flush=True)
    os._exit(0 if m > 100 else 1)


@cap.event
def on_closed():
    pass


threading.Timer(15, lambda: (print("WGC 没给画面", flush=True), os._exit(2))).start()
cap.start()
