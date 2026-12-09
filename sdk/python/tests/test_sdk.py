"""Runs against a built vink.exe without a Child Session:

    $env:VINK_EXE = "..\\..\\target\\debug\\vink.exe"; python -m pytest
"""

import os
from pathlib import Path

import pytest

from vink_sdk import Vink, VinkError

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
