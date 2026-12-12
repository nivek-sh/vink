//! UI Automation: read a window's accessibility tree and act on controls by
//! name. Runs inside the agent, because UI Automation only sees windows on
//! the caller's own desktop.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationExpandCollapsePattern,
    IUIAutomationInvokePattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_ExpandCollapsePatternId,
    UIA_InvokePatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::BSTR;

use crate::process::window_client_screen_rect;

/// UI Automation control type names, indexed from UIA_ButtonControlTypeId
/// (50000).
const CONTROL_TYPES: [&str; 41] = [
    "button",
    "calendar",
    "check_box",
    "combo_box",
    "edit",
    "hyperlink",
    "image",
    "list_item",
    "list",
    "menu",
    "menu_bar",
    "menu_item",
    "progress_bar",
    "radio_button",
    "scroll_bar",
    "slider",
    "spinner",
    "status_bar",
    "tab",
    "tab_item",
    "text",
    "tool_bar",
    "tool_tip",
    "tree",
    "tree_item",
    "custom",
    "group",
    "thumb",
    "data_grid",
    "data_item",
    "document",
    "split_button",
    "window",
    "pane",
    "header",
    "header_item",
    "table",
    "title_bar",
    "separator",
    "semantic_zoom",
    "app_bar",
];

pub fn control_type_name(id: i32) -> &'static str {
    usize::try_from(id - 50_000)
        .ok()
        .and_then(|i| CONTROL_TYPES.get(i).copied())
        .unwrap_or("unknown")
}

/// One control, with bounds relative to the window's client area (the
/// coordinates `click` uses with `client_area: true`).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct UiNode {
    pub depth: u32,
    pub name: String,
    #[serde(rename = "type")]
    pub control_type: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub automation_id: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub class_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub center_x: i32,
    pub center_y: i32,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum UiAction {
    /// Use the control's own action (invoke, toggle, select or expand), and
    /// click its center when it has none.
    #[default]
    Invoke,
    /// Click the control's center with the mouse.
    Click,
    /// Give the control keyboard focus.
    Focus,
    /// Replace the text of an edit control.
    SetValue,
}

/// What to search for.
#[derive(Debug, Clone, Default)]
pub struct UiQuery {
    pub name: Option<String>,
    pub control_type: Option<String>,
    /// Name must equal instead of contain (both case-insensitive).
    pub exact: bool,
}

impl UiQuery {
    fn matches(&self, node: &UiNode) -> bool {
        let name_ok = match &self.name {
            Some(n) if self.exact => node.name.eq_ignore_ascii_case(n),
            Some(n) => node.name.to_lowercase().contains(&n.to_lowercase()),
            None => true,
        };
        let type_ok = self
            .control_type
            .as_deref()
            .is_none_or(|t| node.control_type == t.to_lowercase().replace([' ', '-'], "_"));
        name_ok && type_ok
    }
}

struct Session {
    automation: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    origin: (i32, i32),
}

impl Session {
    fn new(hwnd: isize) -> Result<(Self, IUIAutomationElement)> {
        // Already initialized on this thread is fine.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let automation: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .context("Could not create the UI Automation client")?;
        let root = unsafe { automation.ElementFromHandle(HWND(hwnd as *mut _)) }
            .context("UI Automation cannot see this window")?;
        let walker = unsafe { automation.ControlViewWalker() }?;
        let origin = window_client_screen_rect(hwnd)
            .map(|r| (r.left, r.top))
            .unwrap_or((0, 0));
        Ok((
            Self {
                automation,
                walker,
                origin,
            },
            root,
        ))
    }

    fn node(&self, el: &IUIAutomationElement, depth: u32) -> Result<UiNode> {
        unsafe {
            let r: RECT = el.CurrentBoundingRectangle()?;
            let (x, y) = (r.left - self.origin.0, r.top - self.origin.1);
            let (width, height) = (r.right - r.left, r.bottom - r.top);
            Ok(UiNode {
                depth,
                name: el.CurrentName().map(|b| b.to_string()).unwrap_or_default(),
                control_type: control_type_name(el.CurrentControlType()?.0),
                automation_id: el
                    .CurrentAutomationId()
                    .map(|b| b.to_string())
                    .unwrap_or_default(),
                class_name: el
                    .CurrentClassName()
                    .map(|b| b.to_string())
                    .unwrap_or_default(),
                x,
                y,
                width,
                height,
                center_x: x + width / 2,
                center_y: y + height / 2,
                enabled: el.CurrentIsEnabled()?.as_bool(),
            })
        }
    }

    /// Depth-first walk of the control view, skipping off-screen controls.
    fn walk(
        &self,
        el: &IUIAutomationElement,
        depth: u32,
        max_depth: u32,
        visit: &mut dyn FnMut(&IUIAutomationElement, UiNode) -> bool,
    ) -> Result<bool> {
        let offscreen = unsafe { el.CurrentIsOffscreen() }.is_ok_and(|b| b.as_bool());
        if !offscreen && !visit(el, self.node(el, depth)?) {
            return Ok(false);
        }
        if depth >= max_depth {
            return Ok(true);
        }
        let mut child = unsafe { self.walker.GetFirstChildElement(el) }.ok();
        while let Some(c) = child {
            if !self.walk(&c, depth + 1, max_depth, visit)? {
                return Ok(false);
            }
            child = unsafe { self.walker.GetNextSiblingElement(&c) }.ok();
        }
        Ok(true)
    }
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct TreeResult {
    coordinates: &'static str,
    truncated: bool,
    nodes: Vec<UiNode>,
}

/// Lists the controls of a window, or only those matching `query`.
pub fn tree(hwnd: isize, query: &UiQuery, max_depth: u32, max_nodes: usize) -> Result<TreeResult> {
    let (session, root) = Session::new(hwnd)?;
    let filtering = query.name.is_some() || query.control_type.is_some();
    let mut nodes = Vec::new();
    let mut truncated = false;
    session.walk(&root, 0, max_depth, &mut |_, node| {
        if !filtering || query.matches(&node) {
            if nodes.len() >= max_nodes {
                truncated = true;
                return false;
            }
            nodes.push(node);
        }
        true
    })?;
    drop(session.automation);
    Ok(TreeResult {
        coordinates: "relative to the window client area; click them with client_area: true",
        truncated,
        nodes,
    })
}

fn pattern<T: windows::core::Interface>(
    el: &IUIAutomationElement,
    id: windows::Win32::UI::Accessibility::UIA_PATTERN_ID,
) -> Option<T> {
    unsafe { el.GetCurrentPatternAs::<T>(id) }.ok()
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct ActResult {
    action: PerformedAction,
    control: UiNode,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
enum PerformedAction {
    Focus,
    SetValue,
    Invoke,
    Toggle,
    Select,
    Expand,
    Click,
}

/// Finds the first control matching `query` and performs `action` on it.
pub fn act(
    hwnd: isize,
    query: &UiQuery,
    action: UiAction,
    value: Option<&str>,
) -> Result<ActResult> {
    if query.name.is_none() && query.control_type.is_none() {
        bail!("Give a control name or type to act on");
    }
    let (session, root) = Session::new(hwnd)?;
    let mut found: Option<(IUIAutomationElement, UiNode)> = None;
    session.walk(&root, 0, 64, &mut |el, node| {
        if node.depth > 0 && query.matches(&node) {
            found = Some((el.clone(), node));
            return false;
        }
        true
    })?;
    let Some((el, node)) = found else {
        bail!("No control matches {query:?}. List them with ui_tree.");
    };
    if !node.enabled {
        bail!("Control '{}' is disabled", node.name);
    }
    // Finding the control may have taken a while. What follows is not under
    // the lock of `turns::send`: an app may show a dialog and answer only once
    // a person closes it.
    crate::turns::check()?;

    let done = unsafe {
        match action {
            UiAction::Focus => {
                el.SetFocus()?;
                PerformedAction::Focus
            }
            UiAction::SetValue => {
                let v = value.context("set_value needs a value")?;
                let p: IUIAutomationValuePattern = pattern(&el, UIA_ValuePatternId)
                    .context("This control does not accept a value; use focus and type instead")?;
                p.SetValue(&BSTR::from(v))?;
                PerformedAction::SetValue
            }
            UiAction::Invoke => {
                if let Some(p) = pattern::<IUIAutomationInvokePattern>(&el, UIA_InvokePatternId) {
                    p.Invoke()?;
                    PerformedAction::Invoke
                } else if let Some(p) =
                    pattern::<IUIAutomationTogglePattern>(&el, UIA_TogglePatternId)
                {
                    p.Toggle()?;
                    PerformedAction::Toggle
                } else if let Some(p) =
                    pattern::<IUIAutomationSelectionItemPattern>(&el, UIA_SelectionItemPatternId)
                {
                    p.Select()?;
                    PerformedAction::Select
                } else if let Some(p) =
                    pattern::<IUIAutomationExpandCollapsePattern>(&el, UIA_ExpandCollapsePatternId)
                {
                    p.Expand()?;
                    PerformedAction::Expand
                } else {
                    click_center(&session, &node)?;
                    PerformedAction::Click
                }
            }
            UiAction::Click => {
                click_center(&session, &node)?;
                PerformedAction::Click
            }
        }
    };
    Ok(ActResult {
        action: done,
        control: node,
    })
}

fn click_center(session: &Session, node: &UiNode) -> Result<()> {
    crate::input::send_mouse_click(
        session.origin.0 + node.center_x,
        session.origin.1 + node.center_y,
        crate::protocol::MouseButton::Left,
        false,
        None,
        60,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, ty: &'static str) -> UiNode {
        UiNode {
            depth: 1,
            name: name.into(),
            control_type: ty,
            automation_id: String::new(),
            class_name: String::new(),
            x: 0,
            y: 0,
            width: 10,
            height: 10,
            center_x: 5,
            center_y: 5,
            enabled: true,
        }
    }

    #[test]
    fn maps_control_type_ids() {
        assert_eq!(control_type_name(50000), "button");
        assert_eq!(control_type_name(50004), "edit");
        assert_eq!(control_type_name(50032), "window");
        assert_eq!(control_type_name(50040), "app_bar");
        assert_eq!(control_type_name(49999), "unknown");
        assert_eq!(control_type_name(50041), "unknown");
    }

    #[test]
    fn queries_match_name_and_type() {
        let q = UiQuery {
            name: Some("save".into()),
            control_type: Some("Button".into()),
            exact: false,
        };
        assert!(q.matches(&node("Save as", "button")));
        assert!(!q.matches(&node("Save as", "menu_item")));
        let exact = UiQuery {
            exact: true,
            ..q.clone()
        };
        assert!(!exact.matches(&node("Save as", "button")));
        assert!(exact.matches(&node("SAVE", "button")));
        let by_type = UiQuery {
            name: None,
            control_type: Some("check box".into()),
            exact: false,
        };
        assert!(by_type.matches(&node("Wrap", "check_box")));
    }

    #[test]
    fn reads_the_tree_of_a_real_window() {
        // The console window of this test process, when there is one.
        let hwnd = unsafe { windows::Win32::System::Console::GetConsoleWindow() };
        if hwnd.0.is_null() {
            eprintln!("skipped: no console window");
            return;
        }
        let out = serde_json::to_value(tree(hwnd.0 as isize, &UiQuery::default(), 2, 50).unwrap())
            .unwrap();
        assert!(out["nodes"].as_array().is_some());
    }
}
