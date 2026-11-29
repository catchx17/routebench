"""Bounded HTTP download measurements using independent curl connections."""

import os
import re
import selectors
import subprocess
import time
from dataclasses import dataclass, field
from statistics import median


ERRORS = {
    5: "无法解析代理地址", 6: "无法解析域名", 7: "连接失败", 18: "下载中断",
    28: "连接或下载超时", 35: "TLS 握手失败", 47: "重定向过多",
    52: "服务器未返回响应", 56: "接收数据失败", 60: "证书验证失败",
}

SAMPLE_SECONDS = 0.25
READ_SIZE = 64 * 1024


@dataclass
class Connection:
    process: subprocess.Popen
    started: float
    limit: int
    headers: bytearray = field(default_factory=bytearray)
    header_ms: float = None
    received: int = 0
    error: str = ""

    def read(self, data, now):
        if self.header_ms is None:
            self.headers.extend(data)
            while self.header_ms is None:
                end = self.headers.find(b"\r\n\r\n")
                if end < 0:
                    if len(self.headers) > READ_SIZE:
                        self.error = "HTTP 响应头过长"
                    return 0
                lines = bytes(self.headers[:end]).split(b"\r\n")
                del self.headers[:end + 4]
                status = re.match(rb"HTTP/\S+ (\d{3})(?: |$)", lines[0])
                if not status:
                    self.error = "无效的 HTTP 响应"
                    return 0
                code = int(status[1])
                if code < 200 or code in (301, 302, 303, 307, 308):
                    continue
                if code not in (200, 206):
                    self.error = f"HTTP {code}"
                    return 0
                headers = dict(
                    (key.strip().lower(), value.strip().lower())
                    for line in lines[1:] if b":" in line
                    for key, value in [line.split(b":", 1)]
                )
                if headers.get(b"content-type", b"").split(b";")[0] in (
                    b"text/html", b"application/xhtml+xml",
                ):
                    self.error = "返回了网页，请使用文件直链"
                    return 0
                self.header_ms = (now - self.started) * 1000
            data = self.headers
            self.headers = bytearray()

        size = min(len(data), self.limit - self.received)
        self.received += size
        return size


def start_connection(curl, url, seconds, limit):
    started = time.monotonic()
    process = subprocess.Popen(
        [
            curl, "-q", "--silent", "--http1.1", "--no-buffer", "--include",
            "--suppress-connect-headers", "--location", "--max-redirs", "5",
            "--proto", "=http,https", "--proto-redir", "=http,https", "--globoff",
            "--connect-timeout", str(min(5, seconds)), "--max-time", str(seconds),
            "--header", "Accept-Encoding: identity", "--range", f"0-{limit - 1}",
            "--user-agent", "Routebench/1.0", "--", url,
        ],
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    return Connection(process, started, limit)


def close_connection(selector, connection, forced=False):
    process = connection.process
    selector.unregister(process.stdout)
    if forced and process.poll() is None:
        process.kill()
    try:
        code = process.wait(timeout=0.2)
    except subprocess.TimeoutExpired:
        process.kill()
        code = process.wait()
    process.stdout.close()
    if not forced and code and not connection.error:
        if code != 28 or not connection.received:
            connection.error = ERRORS.get(code, f"下载失败（curl {code}）")
    if not forced and not connection.received and not connection.error:
        connection.error = "服务器未返回文件数据"


def measure(curl, url, streams, seconds, byte_limit, cancel, on_sample):
    """Use one shared wall-clock interval and a fixed share of the cap per connection."""
    started = last_sample_at = time.monotonic()
    deadline = started + seconds
    count = last_count = 0
    samples = []
    connections = []
    reason = "文件结束"
    elapsed = 0
    selector = selectors.DefaultSelector()

    def sample(now):
        nonlocal last_sample_at, last_count
        interval = now - last_sample_at
        if interval > 0:
            point = {"seconds": round(now - started, 3),
                     "mbps": round((count - last_count) * 8 / interval / 1_000_000, 2)}
            samples.append(point)
            on_sample(point, count)
            last_sample_at, last_count = now, count

    try:
        for index in range(streams):
            if cancel.is_set():
                break
            share = byte_limit // streams + int(index < byte_limit % streams)
            connection = start_connection(curl, url, seconds, share)
            connections.append(connection)
            selector.register(connection.process.stdout, selectors.EVENT_READ, connection)

        while selector.get_map():
            now = time.monotonic()
            if cancel.is_set() or now >= deadline:
                reason = "手动停止" if cancel.is_set() else "达到时长上限"
                break
            events = selector.select(min(0.05, deadline - now))
            now = time.monotonic()
            if now >= deadline or cancel.is_set():
                continue
            for key, _ in events:
                connection = key.data
                data = os.read(key.fd, READ_SIZE)
                if not data:
                    close_connection(selector, connection)
                    continue
                count += connection.read(data, now)
                if connection.error or connection.received == connection.limit:
                    close_connection(selector, connection, forced=True)
            if now - last_sample_at >= SAMPLE_SECONDS:
                sample(now)
        if cancel.is_set():
            reason = "手动停止"
        elif count == byte_limit:
            reason = "达到流量上限"

        end = min(time.monotonic(), deadline)
        elapsed = max(end - started, 0.001)
        if count != last_count or (samples and end - last_sample_at >= 0.05):
            sample(end)
    finally:
        for key in list(selector.get_map().values()):
            close_connection(selector, key.data, forced=True)
        selector.close()

    successful = sum(connection.received > 0 and not connection.error for connection in connections)
    errors = list(dict.fromkeys(connection.error for connection in connections if connection.error))
    if successful < streams and reason == "达到时长上限":
        errors.append("部分连接在限时内未能完成下载")
    first_bytes = [connection.header_ms for connection in connections if connection.received]
    return {
        "streams": streams,
        "successful": successful,
        "state": ("cancelled" if cancel.is_set() else
                  "error" if not count else
                  "partial" if successful < streams else "done"),
        "mbps": round(count * 8 / elapsed / 1_000_000, 2) if count else None,
        "ttfb_ms": round(median(first_bytes)) if first_bytes else None,
        "bytes": count,
        "seconds": round(elapsed, 3),
        "reason": reason,
        "errors": errors,
        "samples": samples,
    }
