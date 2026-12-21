import json
import os
import socket
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

# 默认转发到腾讯混元（hy4-flash），与 APIKeys.key 中 hy 的 base_url 对应。
# 客户端请求路径为 /v1/chat/completions，所以这里不带 /v1。
UPSTREAM = os.environ.get("DS_PROXY_UPSTREAM", "https://tokenhub.tencentmaas.com").rstrip("/")

# 本机 IPv6 不通时，urllib 会先尝试 AAAA 记录并一直等到 TCP 超时
# （几十秒）才回退到 IPv4。默认强制只解析 IPv4，可用环境变量关闭。
if os.environ.get("DS_PROXY_IPV4_ONLY", "1") != "0":
    _orig_getaddrinfo = socket.getaddrinfo

    def _ipv4_getaddrinfo(host, port, family=0, type=0, proto=0, flags=0):
        if family in (0, socket.AF_UNSPEC):
            family = socket.AF_INET
        return _orig_getaddrinfo(host, port, family, type, proto, flags)

    socket.getaddrinfo = _ipv4_getaddrinfo
LISTEN_HOST = "127.0.0.1"
LISTEN_PORT = 18080
HOP_BY_HOP = {
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def _send_json(self, status, payload, content_type="application/json"):
        data = payload if isinstance(payload, bytes) else json.dumps(payload).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(data)

    def _forward(self):
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length > 0 else b""

        # 仅对 chat/completions 注入关闭思考模式的参数
        path = urllib.parse.urlsplit(self.path).path
        if path.rstrip("/").endswith("/chat/completions") and body:
            try:
                payload = json.loads(body.decode("utf-8"))
                if isinstance(payload, dict):
                    payload["thinking"] = {"type": "disabled"}
                    body = json.dumps(payload, ensure_ascii=False).encode("utf-8")
            except Exception:
                pass

        url = UPSTREAM + self.path
        headers = {
            k: v for k, v in self.headers.items() if k.lower() not in HOP_BY_HOP
        }
        req = urllib.request.Request(url, data=body or None, headers=headers, method=self.command)

        try:
            resp = urllib.request.urlopen(req, timeout=120)
        except urllib.error.HTTPError as e:
            self._send_json(e.code, e.read(), e.headers.get("Content-Type", "application/json"))
            return
        except Exception as e:
            self._send_json(502, {"error": str(e)})
            return

        with resp:
            status = resp.status
            upstream_headers = resp.getheaders()
            content_length = None
            for k, v in upstream_headers:
                if k.lower() == "content-length":
                    content_length = v
            no_body = self.command == "HEAD" or status in (204, 304) or 100 <= status < 200
            chunked = content_length is None and not no_body

            self.send_response(status)
            for k, v in upstream_headers:
                if k.lower() not in HOP_BY_HOP:
                    self.send_header(k, v)
            if content_length is not None:
                self.send_header("Content-Length", content_length)
            elif chunked:
                self.send_header("Transfer-Encoding", "chunked")
            self.end_headers()

            if no_body:
                return

            try:
                while True:
                    # read1 返回当前已到达的数据，不会为了凑满缓冲区而阻塞，
                    # 保证 SSE 流式输出可以逐块转发。
                    chunk = resp.read1(65536)
                    if not chunk:
                        break
                    if chunked:
                        self.wfile.write(b"%X\r\n" % len(chunk) + chunk + b"\r\n")
                    else:
                        self.wfile.write(chunk)
                    self.wfile.flush()
                if chunked:
                    self.wfile.write(b"0\r\n\r\n")
                    self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
                # 客户端提前断开
                self.close_connection = True

    def do_POST(self):
        self._forward()

    def do_GET(self):
        self._forward()

    def do_HEAD(self):
        self._forward()

    def log_message(self, fmt, *args):
        print(f"[ds_proxy] {self.address_string()} - {fmt % args}")


if __name__ == "__main__":
    port = int(os.environ.get("DS_PROXY_PORT", LISTEN_PORT))
    server = ThreadingHTTPServer((LISTEN_HOST, port), Handler)
    print(f"Listening on http://{LISTEN_HOST}:{port}/v1 -> {UPSTREAM}")
    server.serve_forever()
