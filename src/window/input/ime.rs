//! Input methods (for Japanese, Chinese, Korean, on-screen keyboards, ...): the compositor
//! connects them to the input that's being typed into, by text-input-unstable-v3.

use crate::{host::Msg, ui::input::edit::Preedit, ui::TextInput, App, Own};
use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{globals::GlobalList, protocol::wl_seat::WlSeat, Connection, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3,
    zwp_text_input_v3::{self, ChangeCause, ContentHint, ContentPurpose, ZwpTextInputV3},
};

#[derive(Default)]
pub struct Composing {
    manager: Option<ZwpTextInputManagerV3>,
    input: Option<ZwpTextInputV3>,
    /// the window has the input methods' attention
    entered: bool,
    /// what's being typed into, and what the compositor was told of it last
    now: Option<TextInput>,
    told: Option<TextInput>,
    /// the change came from the input method (it's told which)
    by_method: bool,
    // what came since the last "done"
    preedit: Option<Preedit>,
    commit: String,
    delete: (usize, usize),
}

impl Composing {
    pub fn new(globals: &GlobalList, qh: &QueueHandle<App>) -> Composing {
        // (version 2 ties the caret's place to the window's next frame, which another thread
        // commits: the caret's window would lag behind when nothing else is drawn)
        Composing { manager: globals.bind(qh, 1..=1, Own).ok(), ..Default::default() }
    }

    pub fn seat(&mut self, qh: &QueueHandle<App>, seat: &WlSeat) {
        if self.input.is_none() {
            self.input = self.manager.as_ref().map(|m| m.get_text_input(seat, qh, Own));
        }
    }

    pub fn set(&mut self, t: Option<TextInput>) {
        self.now = t;
        self.tell();
    }

    fn tell(&mut self) {
        let by_method = std::mem::take(&mut self.by_method);
        let Some(i) = self.input.as_ref().filter(|_| self.entered) else { return };
        if self.now == self.told {
            return;
        }
        let Some(t) = &self.now else {
            i.disable();
            i.commit();
            self.told = None;
            return;
        };
        if self.told.as_ref().map(|o| o.elem) != Some(t.elem) {
            if self.told.is_some() {
                i.disable();
                i.commit();
            }
            i.enable();
        }
        match &t.text {
            Some((text, caret, anchor)) => {
                i.set_surrounding_text(text.clone(), *caret as i32, *anchor as i32);
                i.set_text_change_cause(if by_method { ChangeCause::InputMethod } else { ChangeCause::Other });
                i.set_content_type(ContentHint::None, ContentPurpose::Normal);
            }
            None => i.set_content_type(ContentHint::HiddenText | ContentHint::SensitiveData, ContentPurpose::Password),
        }
        let [x, y, w, h] = t.rect;
        i.set_cursor_rectangle(x, y, w, h);
        i.commit();
        self.told = self.now.clone();
    }
}

impl Dispatch2<ZwpTextInputManagerV3, App> for Own {
    fn event(
        &self,
        _: &mut App,
        _: &ZwpTextInputManagerV3,
        _: <ZwpTextInputManagerV3 as wayland_client::Proxy>::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
    }
}

impl Dispatch2<ZwpTextInputV3, App> for Own {
    fn event(&self, app: &mut App, _: &ZwpTextInputV3, event: zwp_text_input_v3::Event, _: &Connection, _: &QueueHandle<App>) {
        use zwp_text_input_v3::Event;
        let c = &mut app.composing;
        match event {
            Event::Enter { .. } => {
                c.entered = true;
                c.told = None;
                c.tell();
            }
            Event::Leave { .. } => {
                c.entered = false;
                c.told = None;
                let _ = app.to_host.send(Msg::Compose { before: 0, after: 0, commit: String::new(), preedit: None });
            }
            Event::PreeditString { text, cursor_begin, cursor_end } => {
                c.preedit = text.filter(|t| !t.is_empty()).map(|text| {
                    let at = |v: i32| usize::try_from(v).ok().filter(|v| text.is_char_boundary(*v));
                    let cursor = at(cursor_begin).zip(at(cursor_end));
                    Preedit { text, cursor }
                });
            }
            Event::CommitString { text } => c.commit = text.unwrap_or_default(),
            Event::DeleteSurroundingText { before_length, after_length } => c.delete = (before_length as usize, after_length as usize),
            Event::Done { .. } => {
                let (before, after) = std::mem::take(&mut c.delete);
                let (commit, preedit) = (std::mem::take(&mut c.commit), c.preedit.take());
                c.by_method = true;
                if !crate::input_blocked() {
                    let _ = app.to_host.send(Msg::Compose { before, after, commit, preedit });
                }
            }
            _ => {}
        }
    }
}
