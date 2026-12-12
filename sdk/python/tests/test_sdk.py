"""Runs against a built vink.exe without a Child Session:

    $env:VINK_EXE = "..\\..\\target\\debug\\vink.exe"; python -m pytest
"""

import json
import os
from pathlib import Path

import pytest

from vink_sdk import Vink, VinkError

from vink_sdk._client import ToolResult

EXE = os.environ.get("VINK_EXE", "vink")
LOGO = str(Path(__file__).resolve().parents[3] / "assets" / "vink.png")


def test_lists_tools_and_calls_one():
    with Vink(exe=EXE) as vink:
        assert any(t["name"] == "vink_screenshot" for t in vink.tools())
        assert vink.diff(LOGO, LOGO).data["matches"] is True


def test_tool_errors_raise():
    with Vink(exe=EXE) as vink:
        with pytest.raises(VinkError):
            vink.call("vink_click", x="left", y=1)


def answering(*results):
    """A Vink that gets these answers, and the calls it made."""
    vink, calls, left = Vink.__new__(Vink), [], list(results)

    def request(method, params=None):
        calls.append(params)
        return left.pop(0)

    vink._request = request
    return vink, calls


def said(data, *more):
    return {"content": [{"type": "text", "text": json.dumps(data)}, *more], "isError": False}


IMAGE = {"type": "image", "data": "AAEC", "mimeType": "image/png"}


def test_an_answer_with_an_image_has_data():
    vink, _ = answering(said({"met": True, "screenshot": {"path": "x.png"}}, IMAGE))
    result = vink.call("vink_wait_visual", condition="stable", screenshot=True)
    assert isinstance(result, ToolResult)
    assert result.data["met"] is True and result.data["screenshot"]["path"] == "x.png"
    assert result.images == [b"\x00\x01\x02"]


def test_an_older_vink_may_add_a_second_text():
    vink, _ = answering(said({"met": True}, IMAGE, {"type": "text", "text": "{}"}))
    assert vink.call("vink_wait_visual", condition="stable").data == {"met": True}


def test_an_error_says_its_code():
    content = [{"type": "text", "text": "No matching event"}]
    details = {"code": "timeout", "after_seq": 7}
    vink, _ = answering(
        {"content": content, "isError": True, "_meta": {"vink/error": details}},
        {"content": content, "isError": True},
    )
    with pytest.raises(VinkError, match="No matching event") as e:
        vink.call("vink_wait_event")
    assert (e.value.code, e.value.details["after_seq"]) == ("timeout", 7)
    with pytest.raises(VinkError) as e:
        vink.call("vink_wait_event")
    assert (e.value.code, e.value.details) == (None, {})


def test_click_text_clicks_the_window_it_read():
    found = {"frame_id": "7-1", "matches": [{"center_x": 5, "center_y": 6}]}
    vink, calls = answering(said(found), said({}))
    vink.click_text("Save", title="Notes", lang="en-US", button="right")
    assert [c["name"] for c in calls] == ["vink_ocr", "vink_click"]
    assert calls[0]["arguments"] == {"find": "Save", "title": "Notes", "lang": "en-US", "client_area": True}
    assert calls[1]["arguments"] == {"x": 5, "y": 6, "frame_id": "7-1", "client_area": True, "button": "right"}


def test_window_tools_expose_run_id_and_instance():
    with Vink(exe=EXE) as vink:
        by_name = {t["name"]: t["inputSchema"].get("properties", {}) for t in vink.tools()}
        for name in ("vink_screenshot", "vink_key", "vink_click", "vink_gamepad", "vink_act"):
            assert "run_id" in by_name[name], name
            assert "instance" in by_name[name], name
        assert "instance" in by_name["vink_verify_change"]
        with pytest.raises(VinkError, match="--profile"):
            vink.screenshot(instance="b")
