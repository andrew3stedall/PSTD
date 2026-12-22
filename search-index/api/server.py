"""Loopback REST gateway for the owner-only mail-index socket."""
import argparse
import base64
import binascii
import hashlib
import hmac
import json
import re
import secrets
import shutil
import socket
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

from lists import FIND_TIMEOUT, ID, PAGE, ListError, Lists

MAX_REQUEST = 60 * 1024
MAX_FRAME = 64 * 1024
MAX_RESPONSE = 16 * 1024 * 1024
# Frames of saved lists, which the index service takes and makes larger than others.
MAX_CARDS_FRAME = 4 * 1024 * 1024
MAX_MATCHES_RESPONSE = 1024 * 1024 * 1024
# Requests answered at once. The index service takes 384 connections.
MAX_PARALLEL = 128
TOKEN = re.compile(r"[A-Za-z0-9._~+/=-]{1,512}")


STATUS = {"access_denied": 403, "invalid_query": 400, "unsupported_query": 400, "not_found": 404,
          "partial_coverage": 409, "list_not_ready": 409, "too_many_lists": 409, "budget_exhausted": 422}


class ApiError(Exception):
    def __init__(self, status, code):
        self.status = status
        self.body = {"error": {"code": code}}


def encode(value):
    return json.dumps(value, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def decode(data):
    def object_pairs(pairs):
        result = {}
        for key, value in pairs:
            if key in result:
                raise ValueError("repeated key")
            result[key] = value
        return result

    def invalid_constant(_):
        raise ValueError("invalid constant")

    return json.loads(data.decode("utf-8"), object_pairs_hook=object_pairs,
                      parse_constant=invalid_constant)


def opaque(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def unpack(value):
    data = base64.b64decode(value + "=" * (-len(value) % 4), altchars=b"-_", validate=True)
    if opaque(data) != value:
        raise ValueError("noncanonical identifier")
    return data


def finish(hits, query, searching=True):
    """Adds the identifier and the places that matched to hits of the index."""
    for hit in hits:
        hit["id"] = opaque(encode([hit["scope"], hit["key"]]))
        hit["matched_sources"] = []
        if searching:
            hit["matched_sources"] = [
                {"field": field} for field in ("subject", "body") if field in query
            ]
            hit["matched_sources"].extend(
                {"field": "attachment_" + field, "attachment_key": key}
                for key in hit["matched_attachments"]
                for field in ("name", "content") if field in query.get("attachment", {})
            )
            hit["matched_sources"].extend(
                source for source in hit.pop("matched_anywhere", [])
                if source not in hit["matched_sources"]
            )


class Gateway:
    def __init__(self, path, lease, rate):
        self.path = str(path)
        self.lease = lease
        self.rate = rate
        self.key = secrets.token_bytes(32)
        self.window = -1
        self.requests = 0
        self.lock = threading.Lock()
        self.lists = None

    def index(self, request, timeout=5, most=MAX_FRAME, answer=MAX_RESPONSE):
        frame = encode(request) + b"\n"
        if len(frame) > most:
            raise ApiError(413, "request_too_large")
        try:
            with socket.socket(socket.AF_UNIX) as conn:
                conn.settimeout(timeout)
                conn.connect(self.path)
                conn.sendall(frame)
                with conn.makefile("rb") as reader:
                    line = reader.readline(answer + 1)
                    if len(line) > answer or not line.endswith(b"\n"):
                        raise ValueError("invalid response frame")
                    return decode(line)
        except (OSError, ValueError, RecursionError):
            raise ApiError(503, "unavailable") from None

    def binding(self, token, query):
        return hmac.digest(self.key, encode([token, query]), "sha256").hex()

    def sign(self, page, expiry, binding):
        payload = encode([page, expiry, binding])
        return opaque(payload + hmac.digest(self.key, payload, "sha256"))

    def resume(self, cursor, binding):
        try:
            raw = unpack(cursor)
            payload, tag = raw[:-32], raw[-32:]
            if not hmac.compare_digest(hmac.digest(self.key, payload, "sha256"), tag):
                raise ValueError("invalid signature")
            page, expiry, expected = decode(payload)
            if not hmac.compare_digest(binding, expected):
                raise ValueError("binding mismatch")
        except (TypeError, ValueError, binascii.Error):
            raise ApiError(400, "invalid_cursor") from None
        if time.monotonic() >= expiry:
            raise ApiError(410, "cursor_expired")
        return page, expiry

    def keep_lists(self, directory, days, most):
        self.lists = Lists(directory, self.find_all, self.cards, days, most)

    def find_all(self, token, query, strict, most, seconds=None):
        within = {} if seconds is None else {"within_ms": int(seconds * 1000)}
        try:
            response = self.index({"find_all": {
                "token": token, "query": query, "most": most, "require_complete": strict, **within,
            }}, FIND_TIMEOUT, answer=MAX_MATCHES_RESPONSE)
        except ApiError as exc:
            raise ListError(exc.body["error"]["code"]) from None
        if "error" in response:
            raise ListError(response["error"]["code"])
        return response

    def cards(self, token, query, matches):
        response = self.index({"cards": {"token": token, "matches": matches}}, 30, MAX_CARDS_FRAME)
        if "error" in response:
            raise ListError(response["error"]["code"])
        finish([card for card in response["cards"] if card], query)
        return response["cards"]

    def saved(self, token, method, url, body):
        """The routes under /v1/lists. Returns a file for an export."""
        path = url.path.removeprefix("/v1/lists").split("/")[1:]
        if self.lists is None or path and not ID.fullmatch(path[0]) or url.query and path[1:] != ["matches"]:
            raise ApiError(404, "not_found")
        try:
            # Without a grant, not even the lists' names can be seen.
            self.cards(token, {}, [])
            if (method, path) == ("POST", []):
                if (not isinstance(body, dict) or set(body) - {"query", "require_complete"}
                        or not isinstance(body.get("query"), dict)
                        or type(body.get("require_complete", False)) is not bool):
                    raise ApiError(400, "invalid_request")
                made = self.lists.create(token, body["query"], body.get("require_complete", False))
                return 200 if made["state"] == "ready" else 202, made
            if (method, path) == ("GET", []):
                return 200, {"lists": self.lists.all(token)}
            if (method, path[1:]) == ("GET", []):
                return 200, self.lists.shown(self.lists.get(token, path[0]))
            if (method, path[1:]) == ("DELETE", []):
                self.lists.delete(token, path[0])
                return 200, {"deleted": path[0]}
            if (method, path[1:]) == ("GET", ["matches"]):
                params = parse_qs(url.query, keep_blank_values=True, max_num_fields=2)
                offset, limit = params.pop("offset", ["0"]), params.pop("limit", [str(PAGE)])
                if (params or len(offset) != 1 or len(limit) != 1 or not re.fullmatch("[0-9]{1,9}", offset[0])
                        or not re.fullmatch("[0-9]{1,2}", limit[0]) or not 1 <= int(limit[0]) <= PAGE):
                    raise ApiError(400, "invalid_request")
                return 200, self.lists.page(token, path[0], int(offset[0]), int(limit[0]))
            if (method, path[1:]) == ("GET", ["export"]):
                return 200, self.lists.export(token, path[0])
        except ListError as exc:
            code = str(exc)
            raise ApiError(STATUS.get(code, 503), code) from None
        raise ApiError(404, "not_found")

    def dispatch(self, token, method, target, body):
        with self.lock:
            window = int(time.monotonic())
            if window != self.window:
                self.window, self.requests = window, 0
            self.requests += 1
            throttled = self.requests > self.rate
        if throttled:
            raise ApiError(429, "throttled")

        url = urlsplit(target)
        if url.path == "/v1/lists" or url.path.startswith("/v1/lists/"):
            return self.saved(token, method, url, body)
        searching = method == "POST" and url.path == "/v1/search" and not url.query
        if searching:
            if (not isinstance(body, dict) or set(body) - {"query", "cursor", "require_complete"}
                    or not isinstance(body.get("query"), dict)
                    or type(body.get("require_complete", False)) is not bool):
                raise ApiError(400, "invalid_request")
            query = body["query"]
            strict = body.get("require_complete", False)
            binding = self.binding(token, [query, strict])
            expiry = time.monotonic() + self.lease
            page = None
            if "cursor" in body:
                page, expiry = self.resume(body["cursor"], binding)
            response = self.index({"api_search": {
                "token": token, "query": query, "page": page, "require_complete": strict,
            }})
        elif method == "GET" and url.path.startswith("/v1/messages/"):
            try:
                identifier = url.path.removeprefix("/v1/messages/")
                identity = decode(unpack(identifier))
                params = parse_qs(url.query, keep_blank_values=True, strict_parsing=True,
                                  max_num_fields=1, errors="strict")
                [revision] = params["revision"]
                if (not isinstance(identity, list) or len(identity) != 2
                        or not all(isinstance(v, str) and v for v in identity)
                        or not revision):
                    raise ValueError("invalid identity")
                scope, key = identity
            except (KeyError, ValueError, RecursionError):
                raise ApiError(400, "invalid_request") from None
            response = self.index({"api_open": {
                "token": token, "scope": scope, "key": key, "rev": revision,
            }})
        else:
            raise ApiError(404, "not_found")

        if "error" in response:
            code = response["error"]["code"]
            return STATUS.get(code, 503), response

        if searching and time.monotonic() >= expiry:
            raise ApiError(410, "cursor_expired")
        hits = response["page"]["hits"]
        finish(hits, query if searching else {}, searching)
        result = {"generation": response["generation"],
                  "coverage_warnings": response["coverage_warnings"]}
        if searching:
            after = response["after"]
            result["hits"] = hits
            result["cursor"] = (self.sign({"generation": result["generation"], "after": after},
                                          expiry, binding) if after is not None else None)
        elif hits:
            result["message"] = hits[0]
        else:
            raise ApiError(404, "not_found")
        return 200, result


class Handler(BaseHTTPRequestHandler):
    def setup(self):
        self.request.settimeout(3)
        super().setup()

    def log_message(self, *_args):
        pass

    def respond(self, status, response):
        # An export is a file, any other response a JSON value.
        is_file = hasattr(response, "seek")
        data = b"" if is_file else encode(response)
        size = response.seek(0, 2) if is_file else len(data)
        self.send_response(status)
        if is_file:
            self.send_header("Content-Type", "text/csv; charset=utf-8")
            self.send_header("Content-Disposition", 'attachment; filename="matches.csv"')
        else:
            self.send_header("Content-Type", "application/json")
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        if status == 429:
            self.send_header("Retry-After", "1")
        self.send_header("Content-Length", str(size))
        self.end_headers()
        if is_file:
            with response:
                response.seek(0)
                shutil.copyfileobj(response, self.wfile)
        else:
            self.wfile.write(data)

    def handle_api(self):
        try:
            port = self.server.server_port
            if (self.headers.get_all("Host") not in ([f"127.0.0.1:{port}"], [f"localhost:{port}"])
                    or self.headers.get("Origin") is not None):
                raise ApiError(403, "access_denied")
            auth = self.headers.get_all("Authorization", [])
            scheme, _, token = auth[0].partition(" ") if len(auth) == 1 else ("", "", "")
            if scheme.lower() != "bearer" or not TOKEN.fullmatch(token):
                raise ApiError(401, "authentication_required")
            body = None
            if self.command == "POST":
                lengths = self.headers.get_all("Content-Length", [])
                if (len(lengths) != 1 or not re.fullmatch(r"[0-9]{1,9}", lengths[0])
                        or self.headers.get("Transfer-Encoding") is not None):
                    raise ApiError(400, "invalid_request")
                if self.headers.get_content_type() != "application/json":
                    raise ApiError(415, "invalid_content_type")
                length = int(lengths[0])
                if length > MAX_REQUEST:
                    raise ApiError(413, "request_too_large")
                data = self.rfile.read(length)
                if len(data) != length:
                    raise ApiError(400, "invalid_request")
                body = decode(data)
            status, result = self.server.gateway.dispatch(token, self.command, self.path, body)
        except ApiError as exc:
            status, result = exc.status, exc.body
        except (ValueError, TypeError, RecursionError):
            status, result = 400, {"error": {"code": "invalid_request"}}
        self.respond(status, result)

    do_POST = do_GET = do_DELETE = handle_api


class Server(ThreadingHTTPServer):
    request_queue_size = 128

    def __init__(self, *args):
        super().__init__(*args)
        self.slots = threading.BoundedSemaphore(MAX_PARALLEL)

    def process_request(self, request, client_address):
        # With no free slot, new connections wait in the listen queue.
        self.slots.acquire()
        try:
            super().process_request(request, client_address)
        except BaseException:
            self.slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()

    def handle_error(self, request, client_address):
        # Exception traces can contain request paths and input values.
        pass


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--socket", required=True)
    parser.add_argument("--port", type=int, default=8765)
    parser.add_argument("--lease-seconds", type=int, choices=range(1, 61), default=60)
    parser.add_argument("--requests-per-second", type=int, default=100)
    parser.add_argument("--lists", help="private directory for saved lists; without it there are none")
    parser.add_argument("--list-days", type=int, default=30, help="days until a list is deleted")
    parser.add_argument("--list-matches", type=int, default=100_000, help="most matches in a list")
    args = parser.parse_args()
    if args.requests_per_second < 1:
        parser.error("rate must be positive")
    if args.list_days < 1 or not 1 <= args.list_matches <= 1_000_000:
        parser.error("--list-days must be positive and --list-matches 1 to 1000000")
    with Server(("127.0.0.1", args.port), Handler) as server:
        server.gateway = Gateway(args.socket, args.lease_seconds, args.requests_per_second)
        if args.lists:
            server.gateway.keep_lists(args.lists, args.list_days, args.list_matches)
        server.serve_forever()


if __name__ == "__main__":
    main()
