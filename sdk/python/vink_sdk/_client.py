from __future__ import annotations

import base64
import json
import os
import queue
import subprocess
import threading
from dataclasses import dataclass, field
from typing import Any, Dict, List, Optional


class VinkError(RuntimeError):
    """A vink tool reported an error."""

    def __init__(self, tool: str, message: str, details: Optional[Dict[str, Any]] = None) -> None:
        super().__init__(f"{tool}: {message}")
        self.tool = tool
        self.details = details or {}
        """What vink says of the error for a program, such as ``after_seq`` of vink_wait_event."""
        self.code: Optional[str] = self.details.get("code")
        """Such as ``timeout``, ``stale_frame`` or ``person_in_control``. Most errors have none."""


@dataclass
class ToolResult:
    text: str
    """Text parts joined."""
    data: Any = None
    """What the tool answered, parsed as JSON."""
    images: List[bytes] = field(default_factory=list)
    """Images returned by the tool (PNG or JPEG)."""


def _drop_none(args: Dict[str, Any]) -> Dict[str, Any]:
    return {k: v for k, v in args.items() if v is not None}


_EOF = object()

_META = {
    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
    "io.modelcontextprotocol/clientCapabilities": {},
}


class Vink:
    """A ``vink mcp`` process. Use as a context manager or call :meth:`close`."""

    def __init__(self, exe: str = "vink", port: Optional[int] = None, timeout: float = 120.0) -> None:
        args = [exe] + (["--port", str(port)] if port else []) + ["mcp"]
        self._proc = subprocess.Popen(
            args,
            # `tools()` is for programs, not for a model's context.
            env={**os.environ, "VINK_MCP_TOOLS": "all"},
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        self._timeout = timeout
        self._lock = threading.Lock()
        self._next_id = 1
        self._replies: "queue.Queue[Any]" = queue.Queue()
        threading.Thread(target=self._read_loop, daemon=True).start()
        # MCP 2026-07-28 has no handshake: discovery only checks that the
        # server speaks this revision.
        self._request("server/discover")

    def __enter__(self) -> "Vink":
        return self

    def __exit__(self, *exc: object) -> None:
        self.close()

    def _send(self, msg: Dict[str, Any]) -> None:
        assert self._proc.stdin is not None
        if self._proc.poll() is not None:
            raise RuntimeError(f"vink mcp exited with code {self._proc.returncode}")
        self._proc.stdin.write(json.dumps(msg) + "\n")
        self._proc.stdin.flush()

    def _read_loop(self) -> None:
        assert self._proc.stdout is not None
        for line in self._proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            if "id" in msg:
                self._replies.put(msg)
        self._replies.put(_EOF)

    def _wait_for(self, id: int) -> Dict[str, Any]:
        while True:
            try:
                msg = self._replies.get(timeout=self._timeout)
            except queue.Empty:
                raise TimeoutError(f"vink mcp did not answer within {self._timeout}s") from None
            if msg is _EOF:
                self._replies.put(_EOF)
                raise RuntimeError(f"vink mcp exited with code {self._proc.wait()}")
            if msg.get("id") == id:
                return msg
            # A late reply to an earlier request that timed out: drop it.

    def _request(self, method: str, params: Optional[Dict[str, Any]] = None) -> Any:
        with self._lock:
            id = self._next_id
            self._next_id += 1
            # Stateless MCP: every request names its protocol revision.
            msg: Dict[str, Any] = {
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": {**(params or {}), "_meta": _META},
            }
            self._send(msg)
            reply = self._wait_for(id)
        if "error" in reply:
            raise RuntimeError(reply["error"].get("message", "JSON-RPC error"))
        return reply.get("result")

    def tools(self) -> List[Dict[str, Any]]:
        """Names and schemas of every vink tool."""
        return self._request("tools/list")["tools"]

    def call(self, tool: str, **args: Any) -> ToolResult:
        """Calls any vink MCP tool. Raises VinkError when the tool reports an error."""
        result = self._request("tools/call", {"name": tool, "arguments": _drop_none(args)})
        content = result.get("content", [])
        texts = [c["text"] for c in content if c.get("type") == "text"]
        text = "\n".join(texts)
        if result.get("isError"):
            raise VinkError(tool, text, result.get("_meta", {}).get("vink/error"))
        try:
            # One text is all there is; vink before 0.1.0-alpha.17 could add another.
            data = json.loads(texts[0]) if texts else None
        except ValueError:
            data = None
        images = [base64.b64decode(c["data"]) for c in content if c.get("type") == "image"]
        return ToolResult(text=text, data=data, images=images)

    # Convenience wrappers. Keyword arguments are passed to the tool as-is,
    # so window targeting (profile, instance, run_id, process, title, hwnd,
    # client_area) and observe/observe_ms work everywhere the tool accepts them.

    def status(self) -> ToolResult:
        return self.call("vink_status")

    def doctor(self) -> ToolResult:
        return self.call("vink_doctor")

    def up(self, **args: Any) -> ToolResult:
        return self.call("vink_up", **args)

    def run(self, profile: str, **args: Any) -> ToolResult:
        return self.call("vink_run", profile=profile, **args)

    def stop(self, profile: str) -> ToolResult:
        return self.call("vink_stop", profile=profile)

    def launch(self, exe: str, **args: Any) -> ToolResult:
        return self.call("vink_launch", exe=exe, **args)

    def exec(self, command: str, **args: Any) -> ToolResult:
        return self.call("vink_exec", command=command, **args)

    def windows(self, all: bool = False) -> ToolResult:
        return self.call("vink_windows", all=all)

    def screenshot(self, **target: Any) -> ToolResult:
        """Screenshot; with ``diff=True``, only the region changed since the last one."""
        return self.call("vink_screenshot", **target)

    def click(self, x: int, y: int, **target: Any) -> ToolResult:
        return self.call("vink_click", x=x, y=y, **target)

    def key(self, keys: List[str], **target: Any) -> ToolResult:
        return self.call("vink_key", keys=keys, **target)

    def type(self, text: str, **target: Any) -> ToolResult:
        return self.call("vink_type", text=text, **target)

    def scroll(self, delta: int, **target: Any) -> ToolResult:
        return self.call("vink_scroll", delta=delta, **target)

    def ocr(self, **target: Any) -> ToolResult:
        return self.call("vink_ocr", **target)

    def ui_tree(self, **target: Any) -> ToolResult:
        return self.call("vink_ui_tree", **target)

    def ui_act(self, **target: Any) -> ToolResult:
        return self.call("vink_ui_act", **target)

    def diff(self, expected: str, actual: str, **args: Any) -> ToolResult:
        return self.call("vink_diff", expected=expected, actual=actual, **args)

    def click_text(self, text: str, **args: Any) -> ToolResult:
        """Finds ``text`` with OCR and clicks its center. Raises VinkError when it is not on screen.

        Takes a window target, ``lang`` for OCR, and the options of :meth:`click`, such as ``button``.
        """
        args.setdefault("client_area", True)
        look = {k: args[k] for k in ("title", "lang") if k in args}
        both = {k: args[k] for k in ("profile", "instance", "run_id", "process", "hwnd", "client_area") if k in args}
        click = {k: v for k, v in args.items() if k not in look}
        found = self.ocr(find=text, **look, **both).data or {}
        matches = found.get("matches") or []
        if not matches:
            raise VinkError("click_text", f"'{text}' is not on screen")
        m = matches[0]
        # The frame says which window was read, also when a title chose it.
        return self.click(m["center_x"], m["center_y"], frame_id=found.get("frame_id"), **click)

    def close(self) -> None:
        """Stops the ``vink mcp`` process. The session keeps running."""
        if self._proc.poll() is not None:
            return
        try:
            assert self._proc.stdin is not None
            self._proc.stdin.close()
            self._proc.wait(timeout=2)
        except (OSError, subprocess.TimeoutExpired):
            self._proc.kill()
