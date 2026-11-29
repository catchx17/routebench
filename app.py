"""Serve the Routebench UI and run one test queue at a time."""

import argparse
import json
import os
import shutil
import threading
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit
from uuid import uuid4

from engine import measure


WEB = Path(__file__).resolve().parent / "web"
MIB = 1024 * 1024
SOURCES = [
    {"id": code, "name": name, "region": region, "provider": "DataPacket",
     "url": f"https://{code}.download.datapacket.com/100mb.bin"}
    for code, name, region in [
        ("hkg", "香港", "亚太"), ("tyo", "东京", "亚太"), ("sin", "新加坡", "亚太"),
        ("syd", "悉尼", "亚太"), ("fra", "法兰克福", "欧洲"),
        ("lon", "伦敦", "欧洲"), ("lax", "洛杉矶", "北美"),
    ]
]
ASSETS = {
    "/": ("index.html", "text/html; charset=utf-8"),
    "/app.css": ("app.css", "text/css; charset=utf-8"),
    "/app.js": ("app.js", "text/javascript; charset=utf-8"),
    "/icon.svg": ("icon.svg", "image/svg+xml"),
}
CONNECT_ORIGINS = " ".join(
    f"https://{urlsplit(source['url']).hostname}" for source in SOURCES
)


def validate(config):
    if not isinstance(config, dict):
        raise ValueError("测试设置无效")
    targets = config.get("targets")
    if not isinstance(targets, list) or not 1 <= len(targets) <= 24:
        raise ValueError("每次请选择 1 至 24 个测点")
    sources_by_id = {source["id"]: source for source in SOURCES}
    sources = []
    for target in targets:
        if not isinstance(target, dict):
            raise ValueError("测点设置无效")
        key = target.get("id")
        if not isinstance(key, str) or not key or len(key) > 60:
            raise ValueError("测点 ID 无效")
        if key in sources_by_id:
            sources.append(sources_by_id[key])
            continue
        name = target.get("name")
        url = target.get("url")
        if not isinstance(name, str) or not name.strip() or len(name) > 40:
            raise ValueError("自定义名称需为 1 至 40 个字符")
        if not isinstance(url, str) or len(url) > 2048 or any(
            char.isspace() or ord(char) < 32 or ord(char) == 127 for char in url
        ):
            raise ValueError("请输入有效的文件直链")
        try:
            parsed = urlsplit(url)
            port = parsed.port
        except ValueError:
            raise ValueError("请输入有效的文件直链") from None
        if parsed.scheme not in ("http", "https") or not parsed.hostname or parsed.netloc.endswith(":"):
            raise ValueError("文件直链必须使用 HTTP 或 HTTPS")
        if parsed.username is not None or parsed.password is not None or port == 0:
            raise ValueError("测速地址不能包含登录凭据或无效端口")
        sources.append({"id": key, "name": name.strip(), "region": "自定义",
                        "provider": "", "url": parsed._replace(fragment="").geturl()})
    if len({source["id"] for source in sources}) != len(sources):
        raise ValueError("请勿重复选择测点")
    mode = config.get("mode")
    streams, seconds, cap = (config.get(key) for key in ("streams", "seconds", "cap"))
    if mode not in ("compare", "single", "multi"):
        raise ValueError("请选择测速模式")
    if any(type(value) is not int or value not in options for value, options in [
        (streams, (2, 4, 8)), (seconds, (3, 5, 10)), (cap, (8, 32, 128)),
    ]):
        raise ValueError("线程数、时长或流量设置无效")
    return sources, mode, streams, seconds, cap


class TestQueue:
    def __init__(self, curl):
        self.curl = curl
        self.lock = threading.Lock()
        self.cancel = threading.Event()
        self.current = None

    def snapshot(self):
        with self.lock:
            return json.dumps(self.current, ensure_ascii=False).encode()

    def start(self, config):
        sources, mode, streams, seconds, cap = validate(config)
        with self.lock:
            if self.current and self.current["state"] in ("running", "stopping"):
                raise RuntimeError("已有测速任务在运行")
            modes = [mode] if mode != "compare" else ["single", "multi"]
            self.cancel.clear()
            self.current = {
                "id": uuid4().hex, "state": "running", "modes": modes,
                "streams": streams, "seconds": seconds, "cap": cap, "active": None,
                "rows": [{"source": source,
                          "results": {key: None for key in modes}} for source in sources],
                "total": len(sources) * len(modes), "completed": 0,
            }
            thread = threading.Thread(target=self.run, daemon=True)
            thread.start()

    def stop(self):
        with self.lock:
            if self.current and self.current["state"] == "running":
                self.current["state"] = "stopping"
                self.cancel.set()

    def run(self):
        job = self.current
        try:
            for index, row in enumerate(job["rows"]):
                for mode in job["modes"]:
                    if self.cancel.is_set():
                        return
                    streams = 1 if mode == "single" else job["streams"]
                    active = {"index": index, "mode": mode, "streams": streams,
                              "bytes": 0, "samples": []}

                    def on_sample(point, received):
                        with self.lock:
                            active["bytes"] = received
                            active["samples"].append(point)

                    with self.lock:
                        job["active"] = active
                    result = measure(
                        self.curl, row["source"]["url"], streams, job["seconds"],
                        job["cap"] * MIB, self.cancel, on_sample,
                    )
                    with self.lock:
                        row["results"][mode] = result
                        job["active"] = None
                        job["completed"] += int(result["state"] != "cancelled")
        except Exception as error:
            with self.lock:
                job["error"] = f"测速引擎遇到错误（{type(error).__name__}）"
        finally:
            with self.lock:
                job["active"] = None
                job["state"] = ("error" if "error" in job else
                                "cancelled" if self.cancel.is_set() else "done")


class Handler(BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        pass

    def send(self, status, body, content_type="application/json; charset=utf-8"):
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header(
            "Content-Security-Policy",
            "default-src 'self'; frame-ancestors 'none'; "
            f"connect-src 'self' {CONNECT_ORIGINS} https://api.ipify.org https://api6.ipify.org",
        )
        self.end_headers()
        self.wfile.write(body)

    def json(self, status, body):
        self.send(status, json.dumps(body, ensure_ascii=False).encode())

    def valid_host(self):
        if self.headers.get("Host") == self.server.authority:
            return True
        self.json(403, {"error": "请使用测速工具显示的本机地址"})
        return False

    def do_GET(self):
        if not self.valid_host():
            return
        if self.path == "/api/sources":
            self.json(200, SOURCES)
        elif self.path == "/api/job":
            self.send(200, self.server.queue.snapshot())
        elif self.path in ASSETS:
            name, content_type = ASSETS[self.path]
            self.send(200, (WEB / name).read_bytes(), content_type)
        else:
            self.json(404, {"error": "未找到页面"})

    def do_POST(self):
        if not self.valid_host():
            return
        if self.headers.get("Origin") != f"http://{self.server.authority}":
            self.json(403, {"error": "请求来源无效"})
            return
        if self.headers.get_content_type() != "application/json":
            self.json(415, {"error": "请求格式无效"})
            return
        try:
            length = int(self.headers.get("Content-Length", "0"))
            if not 1 <= length <= 64 * 1024:
                raise ValueError("请求大小无效")
            data = json.loads(self.rfile.read(length))
            if self.path == "/api/job":
                self.server.queue.start(data)
            elif self.path == "/api/stop":
                self.server.queue.stop()
            else:
                self.json(404, {"error": "未找到操作"})
                return
        except (json.JSONDecodeError, UnicodeDecodeError):
            self.json(400, {"error": "请求数据无效"})
            return
        except ValueError as error:
            self.json(400, {"error": str(error)})
            return
        except RuntimeError as error:
            self.json(409, {"error": str(error)})
            return
        self.send(200, self.server.queue.snapshot())


def main():
    parser = argparse.ArgumentParser(description="Routebench 线路测速")
    parser.add_argument("--port", type=int, default=8765, help="本机端口，0 表示自动选择")
    parser.add_argument("--no-open", action="store_true", help="启动时不打开浏览器")
    options = parser.parse_args()
    curl = shutil.which("curl")
    if os.name != "posix" or not curl:
        parser.exit(1, "需要 macOS 或 Linux，以及 curl。\n")
    try:
        server = ThreadingHTTPServer(("127.0.0.1", options.port), Handler)
    except OSError as error:
        parser.exit(1, f"无法启动本机服务：{error}。可使用 --port 0 自动选择端口。\n")
    with server:
        server.authority = f"127.0.0.1:{server.server_port}"
        server.queue = TestQueue(curl)
        address = f"http://{server.authority}"
        print(f"Routebench 已启动：{address}（Ctrl+C 退出）", flush=True)
        if not options.no_open:
            webbrowser.open(address)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            server.queue.stop()


if __name__ == "__main__":
    main()
