//! The recording in the view's window: the menu that starts it, the bar that
//! says so while it lasts, and the click that picks what must be there.

use windows::Win32::Foundation::{HWND, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DrawTextW, FillRect, HDC,
    HGDIOBJ, SelectObject, SetTextColor,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CheckMenuItem, CreatePopupMenu, EnableMenuItem, GetSystemMenu, MF_BYCOMMAND,
    MF_CHECKED, MF_ENABLED, MF_GRAYED, MF_POPUP, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG,
    PM_REMOVE, PeekMessageW, WM_CHAR, WM_DEADCHAR, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
    WM_SYSKEYUP,
};
use windows::core::{PCWSTR, w};

use super::{COLOR_LABEL_TEXT, WindowContext, get_ctx, scale_for_dpi};
use crate::recorder::EndedBy;
use crate::view::control::to_app;
use crate::view::layout::BASE_HEADER_HEIGHT;
use crate::view::record::steps::Typing;
use crate::view::record::{Phase, Wanted};

/// Windows keeps the low four bits of these.
const START: usize = 0x0030;
const STOP: usize = 0x0040;
const PAUSE: usize = 0x0050;
const HIDE: usize = 0x0060;
const TEXT: usize = 0x0070;
const KEYS: usize = 0x0080;
const EXPECT_IMAGE: usize = 0x0090;
const EXPECT_RUNNING: usize = 0x00A0;
const EXPECT_TEXT: usize = 0x00B0;
const EXPECT_CONTROL: usize = 0x00C0;

const TYPING: [(usize, Typing); 3] = [
    (HIDE, Typing::Hide),
    (TEXT, Typing::Text),
    (KEYS, Typing::Keys),
];

/// What the next click in the app picks, instead of going to the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Pick {
    Text,
    Control,
}

impl Pick {
    fn hint(self) -> &'static str {
        match self {
            Self::Text => "Click the text that must be there (Esc cancels)",
            Self::Control => "Click the control that must be there (Esc cancels)",
        }
    }
}

pub(super) fn is_command(wparam: WPARAM) -> bool {
    (START..=EXPECT_CONTROL).contains(&(wparam.0 & 0xFFF0))
}

/// Adds the commands to the window's menu.
pub(super) fn add_menu(hwnd: HWND, offered: bool) {
    unsafe {
        let menu = GetSystemMenu(hwnd, false);
        if !offered {
            let text = w!("Record (open the view with --record FILE)");
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, START, text);
            return;
        }
        let Ok(sub) = CreatePopupMenu() else {
            return;
        };
        let items: [(usize, PCWSTR); 12] = [
            (START, w!("Start recording what I do")),
            (STOP, w!("Stop recording")),
            (PAUSE, w!("Pause")),
            (0, PCWSTR::null()),
            (HIDE, w!("Leave out what I type")),
            (TEXT, w!("Write down the text I type")),
            (KEYS, w!("Write down the keys I press (games)")),
            (0, PCWSTR::null()),
            (EXPECT_IMAGE, w!("Expect what the app shows now")),
            (EXPECT_TEXT, w!("Expect a text: click it")),
            (EXPECT_CONTROL, w!("Expect a control: click it")),
            (EXPECT_RUNNING, w!("Expect the app to be running")),
        ];
        for (id, text) in items {
            let kind = if id == 0 { MF_SEPARATOR } else { MF_STRING };
            let _ = AppendMenuW(sub, kind, id, text);
        }
        // The window's menu destroys it.
        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, w!("Record"));
    }
}

/// The characters that a key message made, which Windows has already posted
/// as messages of their own: an empty text for an accent that waits for its
/// letter, and `None` for a key that makes none or a control character.
///
/// Call it without the window's context: `PeekMessageW` may run the window
/// procedure.
pub(super) fn typed_by(hwnd: HWND, msg: u32, wparam: WPARAM) -> Option<String> {
    /// `VK_PACKET`: its character is all there is, and stays for `WM_CHAR`.
    const PACKET: usize = 0xE7;
    let is_key = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP);
    let recording =
        || unsafe { get_ctx(hwnd) }.is_some_and(|c| c.state.recorder.status().phase == Phase::On);
    if !is_key || wparam.0 == PACKET || !recording() {
        return None;
    }
    let mut units = Vec::new();
    let mut dead = false;
    let mut next = MSG::default();
    while unsafe { PeekMessageW(&mut next, Some(hwnd), WM_CHAR, WM_DEADCHAR, PM_REMOVE) }.as_bool()
    {
        if next.message == WM_CHAR {
            units.push(next.wParam.0 as u16);
        } else {
            dead = true;
        }
    }
    let text = String::from_utf16_lossy(&units);
    let plain = !text.is_empty() && !text.chars().any(char::is_control);
    (plain || dead).then_some(if plain { text } else { String::new() })
}

impl WindowContext {
    /// How much of the window's top the bar takes.
    pub(super) fn bar_height(&self) -> i32 {
        match self.bar() {
            Some(_) => scale_for_dpi(BASE_HEADER_HEIGHT, self.dpi),
            None => 0,
        }
    }

    fn bar(&self) -> Option<String> {
        if let Some(pick) = self.input.pick {
            return Some(pick.hint().into());
        }
        let status = self.state.recorder.status();
        let app = status
            .cell
            .map(|i| self.state.cells[i].lock().label.clone());
        status.bar(&app.unwrap_or_default())
    }

    /// Before the window's title while it records.
    pub(super) fn title_mark(&self) -> &'static str {
        match self.state.recorder.status().phase {
            Phase::Off => "",
            Phase::On => "[RECORDING] ",
            Phase::Paused => "[RECORDING PAUSED] ",
        }
    }

    pub(super) fn draw_bar(&self, dc: HDC, width: i32) {
        let Some(text) = self.bar() else {
            return;
        };
        let area = RECT {
            right: width,
            bottom: self.bar_height(),
            ..Default::default()
        };
        let brush = match self.state.recorder.status().phase {
            Phase::Off => self.res.header_brush,
            Phase::On => self.res.record_brush,
            Phase::Paused => self.res.paused_brush,
        };
        let pad = scale_for_dpi(8, self.dpi);
        let mut inside = RECT {
            left: pad,
            right: (width - pad).max(pad),
            ..area
        };
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = FillRect(dc, &area, brush);
            let old = SelectObject(dc, HGDIOBJ(self.res.label_font.0));
            SetTextColor(dc, COLOR_LABEL_TEXT);
            DrawTextW(
                dc,
                &mut wide,
                &mut inside,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            let _ = SelectObject(dc, old);
        }
    }

    /// The menu offers what can be done now.
    pub(super) fn sync_record_menu(&self, hwnd: HWND) {
        if !self.state.recorder.is_offered() {
            return;
        }
        let status = self.state.recorder.status();
        let on = status.phase == Phase::On;
        let off = status.phase == Phase::Off;
        unsafe {
            let menu = GetSystemMenu(hwnd, false);
            let enable = |id: usize, yes: bool| {
                let state = if yes { MF_ENABLED } else { MF_GRAYED };
                let _ = EnableMenuItem(menu, id as u32, MF_BYCOMMAND | state);
            };
            let check = |id: usize, yes: bool| {
                let state = if yes { MF_CHECKED } else { MF_UNCHECKED };
                CheckMenuItem(menu, id as u32, (MF_BYCOMMAND | state).0);
            };
            enable(START, off);
            enable(STOP, !off);
            enable(PAUSE, !off);
            check(PAUSE, status.phase == Phase::Paused);
            for (id, typing) in TYPING {
                check(id, status.typing == typing);
            }
            for id in [EXPECT_IMAGE, EXPECT_TEXT, EXPECT_CONTROL, EXPECT_RUNNING] {
                enable(id, on);
            }
        }
    }

    /// A command of the menu. Only a person at the window gets here.
    pub(super) fn on_record_command(&mut self, hwnd: HWND, command: usize) {
        let recorder = &self.state.recorder;
        let status = recorder.status();
        self.input.pick = None;
        let shown = |i: usize| self.state.cells[i].lock().shows.map(|s| s.0);
        let window = status.cell.and_then(shown);
        match command {
            START if status.phase == Phase::Off => {
                let started = match self.input.target() {
                    None if !self.input.is_on() => {
                        Err("Turn on 'Control with mouse and keyboard' first".into())
                    }
                    None => Err("Click the app to record first, then start".into()),
                    Some(i) if shown(i).is_none() => Err("The app shows no window yet".into()),
                    Some(i) => recorder.start(&self.state, i).map_err(|e| format!("{e:#}")),
                };
                if let Err(why) = started {
                    recorder.say(format!("Not recording: {why}"));
                }
            }
            STOP => recorder.end(EndedBy::Person),
            PAUSE => recorder.pause(status.phase == Phase::On),
            EXPECT_IMAGE | EXPECT_RUNNING if status.phase == Phase::On => match window {
                Some(window) => recorder.expect(
                    window,
                    if command == EXPECT_IMAGE {
                        Wanted::Image
                    } else {
                        Wanted::Running
                    },
                ),
                None => recorder.say("Not added: the app shows no window"),
            },
            EXPECT_TEXT | EXPECT_CONTROL if status.phase == Phase::On => {
                self.input.pick = Some(if command == EXPECT_TEXT {
                    Pick::Text
                } else {
                    Pick::Control
                });
                self.input.free_mouse();
            }
            _ => {
                if let Some((_, typing)) = TYPING.iter().find(|(id, _)| *id == command) {
                    recorder.set_typing(*typing);
                }
            }
        }
        self.update_input(hwnd);
        super::notify_repaint(&self.state);
    }

    /// The click that picks what must be there. It does not go to the app.
    pub(super) fn on_pick(&mut self, hwnd: HWND, pick: Pick, at: (i32, i32)) {
        self.input.pick = None;
        let recorder = &self.state.recorder;
        let cell = recorder.status().cell;
        let window = cell.and_then(|i| Some(self.state.cells[i].lock().shows?.0));
        let image = cell.and_then(|i| self.image(hwnd, i));
        match (image, window) {
            (Some((image, size)), Some(window)) if image.contains(at) => {
                let at = to_app(image, size, at);
                recorder.expect(
                    window,
                    match pick {
                        Pick::Text => Wanted::Text(at),
                        Pick::Control => Wanted::Control(at),
                    },
                );
            }
            _ => recorder.say("Not added: that is not in the app being recorded"),
        }
        super::notify_repaint(&self.state);
    }

    pub(super) fn cancel_pick(&mut self) {
        self.input.pick = None;
        super::notify_repaint(&self.state);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GetMenuState, PostMessageW, SendMessageW, WM_KILLFOCUS, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_SETFOCUS, WM_SYSCOMMAND,
    };

    use super::*;
    use crate::protocol::LiveEvent;
    use crate::view::control::{ControlOptions, PointerMode, Queued};
    use crate::view::layout::Rect;
    use crate::view::record::RecordOptions;
    use crate::view::tests::state_recording;
    use crate::view::window::create_window;

    const PORT: u16 = 1;

    /// A window that is never shown, with two apps.
    struct View {
        state: std::sync::Arc<crate::view::ViewState>,
        hwnd: HWND,
        folder: PathBuf,
    }

    impl View {
        fn new(name: &str, typing: Typing, on: bool) -> Self {
            let folder = format!("vink-view-rec-window-{name}-{}", std::process::id());
            let folder = std::env::temp_dir().join(folder);
            let state = state_recording(
                &[Some((400, 200)), Some((800, 400))],
                RecordOptions {
                    file: Some(folder.join("demo.jsonl")),
                    force: true,
                    typing,
                },
            );
            let control = ControlOptions {
                on,
                pointer: PointerMode::Free,
                ..Default::default()
            };
            let hwnd = create_window(&state, control, Default::default()).unwrap();
            Self {
                state,
                hwnd,
                folder,
            }
        }

        fn ctx(&self) -> &WindowContext {
            unsafe { get_ctx(self.hwnd) }.unwrap()
        }

        fn send(&self, msg: u32, wparam: usize, lparam: isize) {
            unsafe { SendMessageW(self.hwnd, msg, Some(WPARAM(wparam)), Some(LPARAM(lparam))) };
        }

        fn command(&self, id: usize) {
            self.send(WM_SYSCOMMAND, id, 0);
        }

        fn image(&self, cell: usize) -> Rect {
            self.ctx().image(self.hwnd, cell).unwrap().0
        }

        fn mouse(&self, msg: u32, cell: usize) {
            let at = self.image(cell);
            let (x, y) = (at.x + at.width / 2, at.y + at.height / 2);
            self.send(msg, 0, (y as isize) << 16 | (x as isize & 0xFFFF));
        }

        fn click(&self, cell: usize) {
            self.mouse(WM_LBUTTONDOWN, cell);
            self.mouse(WM_LBUTTONUP, cell);
        }

        /// A key and what Windows makes of it, as its message loop does.
        fn key(&self, vk: u16, scan: isize, chars: &[(u32, char)]) {
            for (msg, c) in chars {
                let c = WPARAM(*c as usize);
                unsafe { PostMessageW(Some(self.hwnd), *msg, c, LPARAM(1)) }.unwrap();
            }
            self.send(WM_KEYDOWN, vk.into(), 1 | scan << 16);
            self.send(WM_KEYUP, vk.into(), 1 | scan << 16);
        }

        fn recorded(&self, cell: usize) -> Vec<Queued> {
            let mut all = self.state.lanes[cell].take_marked();
            all.retain(|q| q.mark.is_some());
            all
        }

        fn can(&self, id: usize) -> bool {
            let menu = unsafe { GetSystemMenu(self.hwnd, false) };
            let state = unsafe { GetMenuState(menu, id as u32, MF_BYCOMMAND) };
            self.ctx().sync_record_menu(self.hwnd);
            assert_ne!(state, u32::MAX, "no such command");
            let state = unsafe { GetMenuState(menu, id as u32, MF_BYCOMMAND) };
            state & MF_GRAYED.0 == 0
        }
    }

    impl Drop for View {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.hwnd) }.unwrap();
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn only_what_the_chosen_app_gets_while_recording_is_marked() {
        let v = View::new("marks", Typing::Text, true);
        v.send(WM_SETFOCUS, 0, 0);
        v.click(1);
        assert_eq!(v.recorded(1), [], "nobody started it");
        assert!(v.can(START) && !v.can(STOP) && !v.can(PAUSE) && !v.can(EXPECT_TEXT));
        assert!(!v.ctx().current_title().contains("RECORDING"));
        let before = v.image(1);

        let recorder = &v.state.recorder;
        let (_trace, _messages) = recorder.open(PORT, 1).unwrap();
        // The bar takes its own place: it covers no app.
        let bar = v.ctx().bar_height();
        assert!(bar > 0);
        assert!((0..2).all(|i| v.image(i).y >= bar), "{before:?}");
        assert!(v.ctx().current_title().starts_with("[RECORDING] "));
        assert!(!v.can(START) && v.can(STOP) && v.can(PAUSE) && v.can(EXPECT_TEXT));

        v.click(1);
        v.key(0x41, 0x1E, &[(WM_CHAR, 'a')]);
        v.key(0xDE, 0x28, &[(WM_DEADCHAR, '\'')]);
        v.key(0x0D, 0x1C, &[(WM_CHAR, '\r')]);
        let marked = v.recorded(1);
        let typed: Vec<_> = marked
            .iter()
            .filter(|q| matches!(q.event, LiveEvent::Key { down: true, .. }))
            .map(|q| q.mark.as_ref().unwrap().typed.as_deref())
            .collect();
        assert_eq!(typed, [Some("a"), Some(""), None]);
        assert_eq!(marked[0].mark.as_ref().unwrap().size, Some((800, 400)));

        // The other app's input is not part of it.
        v.click(0);
        v.key(0x41, 0x1E, &[(WM_CHAR, 'a')]);
        assert_eq!((v.recorded(0), v.recorded(1)), (vec![], vec![]));

        // Nor what is pressed while another window is in front.
        v.click(1);
        v.send(WM_KEYDOWN, 0x57, 0x11 << 16);
        v.recorded(1);
        v.send(WM_KILLFOCUS, 0, 0);
        let up = v.recorded(1);
        assert_eq!(up.len(), 1);
        assert!(up[0].mark.as_ref().unwrap().let_go);
        v.key(0x41, 0x1E, &[(WM_CHAR, 'a')]);
        assert_eq!(v.recorded(1), []);

        // Paused from the menu: the app still gets it.
        v.send(WM_SETFOCUS, 0, 0);
        v.command(PAUSE);
        assert!(v.ctx().current_title().starts_with("[RECORDING PAUSED] "));
        v.click(1);
        assert!(!v.state.lanes[1].take_marked().is_empty());
        v.command(PAUSE);
        v.click(1);
        assert!(!v.recorded(1).is_empty());
        v.command(STOP);
        v.click(1);
        assert_eq!(v.recorded(1), []);
    }

    #[test]
    fn hidden_characters_stay_in_the_window() {
        let v = View::new("hide", Typing::Hide, true);
        v.send(WM_SETFOCUS, 0, 0);
        v.click(0);
        let (_trace, _messages) = v.state.recorder.open(PORT, 0).unwrap();
        v.recorded(0);
        let typed = || v.recorded(0)[0].mark.clone().unwrap();
        v.key(0x41, 0x1E, &[(WM_CHAR, 'a')]);
        assert_eq!(typed().typed.as_deref(), Some(""));
        // Changed on the way, from the menu.
        v.command(TEXT);
        v.key(0x41, 0x1E, &[(WM_CHAR, 'a')]);
        assert_eq!(typed().typed.as_deref(), Some("a"));
        v.command(HIDE);
        v.key(0x41, 0x1E, &[(WM_CHAR, 'a')]);
        assert_eq!(typed().typing, Typing::Hide);
    }

    #[test]
    fn a_click_that_picks_does_not_reach_the_app() {
        let v = View::new("pick", Typing::Hide, true);
        v.send(WM_SETFOCUS, 0, 0);
        v.click(0);
        let (_trace, messages) = v.state.recorder.open(PORT, 0).unwrap();
        v.state.cells[0].lock().shows = Some((7, crate::provenance::Area::Client));
        v.state.lanes[0].take();
        v.command(EXPECT_TEXT);
        assert!(v.ctx().bar().unwrap().contains("Click the text"));
        v.click(0);
        assert_eq!(v.state.lanes[0].take(), []);
        let asked: Vec<_> = messages.try_iter().collect();
        assert!(
            matches!(
                asked[..],
                [crate::view::record::Message::Expect(
                    7,
                    Wanted::Text((190..=210, 90..=110))
                )]
            ),
            "one check, in the middle"
        );
        // Esc goes back, and only then to the app.
        v.command(EXPECT_CONTROL);
        v.key(0x1B, 0x01, &[]);
        assert_eq!(v.state.lanes[0].take(), []);
        v.key(0x1B, 0x01, &[]);
        assert_eq!(v.state.lanes[0].take().len(), 2);
        // Over the other app there is nothing to pick.
        v.command(EXPECT_CONTROL);
        v.click(1);
        assert!(v.ctx().bar().unwrap().contains("Not added"));
        assert_eq!(messages.try_iter().count(), 0);
    }

    #[test]
    fn it_does_not_start_without_an_app_that_gets_input() {
        let v = View::new("start", Typing::Hide, false);
        v.command(START);
        assert!(v.ctx().bar().unwrap().contains("Turn on"), "control is off");
        let v = View::new("start-two", Typing::Hide, true);
        v.command(START);
        assert!(v.ctx().bar().unwrap().contains("Click the app"));
        assert_eq!(v.state.recorder.status().phase, Phase::Off);
        assert!(!v.folder.exists());
    }
}
