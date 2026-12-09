"""vink SDK for Python.

Drives vink through ``vink mcp`` over stdio, so it gets every MCP tool
(screenshots with diff, OCR, UI Automation, input with observe, profiles)
and the same named-pipe checks the vink CLI does.

    from vink_sdk import Vink

    with Vink() as vink:
        vink.run("notepad")
        vink.type("hello", process="notepad.exe")
        png = vink.screenshot(process="notepad.exe").images[0]
"""

from ._client import ToolResult, Vink, VinkError

__all__ = ["Vink", "VinkError", "ToolResult"]
__version__ = "0.1.0"
