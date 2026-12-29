//! In Win32 key mode ConPTY consumes CSI 200~/201~ and reports CR as an
//! ordinary Return. Request VT input before reading any events. In this mode
//! even arrows and mouse reports arrive as UTF-16 sequences, and crossterm's
//! Windows key parser discards control characters with virtual key code 0.
use std::{io, thread};

use crossterm::event::{
    Event, KeyCode as K, KeyEvent, KeyModifiers as M, MouseButton, MouseEvent, MouseEventKind,
};
use crossterm_winapi::{Console, ConsoleMode, Handle, InputRecord};
use futures::{channel::mpsc, Stream, StreamExt};
use winapi::um::{
    synchapi::WaitForSingleObject, winbase::WAIT_OBJECT_0, wincon::ENABLE_VIRTUAL_TERMINAL_INPUT,
};

type Sender = mpsc::UnboundedSender<io::Result<Event>>;

struct Reader {
    thread: Option<thread::JoinHandle<()>>,
    rx: mpsc::UnboundedReceiver<io::Result<Event>>,
    mode: ConsoleMode,
    original: u32,
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.rx.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = self.mode.set_mode(self.original);
    }
}

pub(super) fn events() -> io::Result<impl Stream<Item = io::Result<Event>> + Unpin> {
    let handle = Handle::current_in_handle()?;
    let mode = ConsoleMode::from(handle.clone());
    let original = mode.mode()?;
    let (tx, rx) = mpsc::unbounded();
    let mut reader = Reader {
        thread: None,
        rx,
        mode,
        original,
    };
    reader
        .mode
        .set_mode(original | ENABLE_VIRTUAL_TERMINAL_INPUT)?;
    reader.thread = Some(thread::Builder::new().spawn(move || {
        if let Err(error) = read(handle, &tx) {
            let _ = tx.unbounded_send(Err(error));
        }
    })?);
    Ok(futures::stream::poll_fn(move |cx| {
        reader.rx.poll_next_unpin(cx)
    }))
}

fn read(handle: Handle, tx: &Sender) -> io::Result<()> {
    let console = Console::from(handle.clone());
    let mut parser = Parser::default();
    let emit = |event| {
        let _ = tx.unbounded_send(Ok(event));
    };
    let mut high = None;
    while !tx.is_closed() {
        // Only a bare Esc needs disambiguation. A paste may span arbitrarily
        // many reads, including pauses, without dispatching embedded keys.
        let wait = if parser.sequence == "\x1b" { 30 } else { 100 };
        // SAFETY: handle owns a live CONIN$ handle for the entire wait.
        match unsafe { WaitForSingleObject(*handle, wait) } {
            WAIT_OBJECT_0 => (),
            winapi::shared::winerror::WAIT_TIMEOUT => {
                if parser.sequence == "\x1b" {
                    parser.sequence.clear();
                    emit(key(K::Esc, M::NONE));
                }
                continue;
            }
            _ => return Err(io::Error::last_os_error()),
        }
        for record in console.read_console_input()? {
            match record {
                InputRecord::WindowBufferSizeEvent(r) => {
                    emit(Event::Resize(r.size.x as u16, r.size.y as u16))
                }
                InputRecord::KeyEvent(k) if k.key_down && k.u_char != 0 => {
                    for _ in 0..k.repeat_count {
                        if (0xd800..=0xdbff).contains(&k.u_char) {
                            high = Some(k.u_char);
                            continue;
                        }
                        for c in char::decode_utf16(high.take().into_iter().chain([k.u_char])) {
                            parser.push(c.unwrap_or(char::REPLACEMENT_CHARACTER), emit);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct Parser {
    sequence: String,
    paste: Option<String>,
}

fn key(code: K, mods: M) -> Event {
    Event::Key(KeyEvent::new(code, mods))
}

impl Parser {
    fn push(&mut self, c: char, emit: impl Fn(Event)) {
        const END: &str = "\x1b[201~";
        if let Some(text) = &mut self.paste {
            text.push(c);
            if text.ends_with(END) {
                text.truncate(text.len() - END.len());
                emit(Event::Paste(self.paste.take().unwrap()));
            }
            return;
        }
        if c == '\x1b' {
            if self.sequence == "\x1b" {
                emit(key(K::Esc, M::NONE));
            }
            self.sequence.clear();
            self.sequence.push(c);
            return;
        }
        if self.sequence == "\x1b" && matches!(c, '[' | 'O') {
            self.sequence.push(c);
            return;
        }
        if self.sequence.len() >= 2 {
            if ('@'..='~').contains(&c) {
                let args = &self.sequence[2..];
                if args == "200" && c == '~' {
                    self.paste = Some(String::new());
                } else if let Some(event) = sequence(args, c) {
                    emit(event);
                }
                self.sequence.clear();
            } else if self.sequence.len() < 64 {
                self.sequence.push(c);
            }
            return;
        }
        let mut mods = if self.sequence.is_empty() {
            M::NONE
        } else {
            M::ALT
        };
        self.sequence.clear();
        let code = match c {
            '\r' => K::Enter,
            '\t' => K::Tab,
            '\x7f' | '\x08' => K::Backspace,
            '\x01'..='\x1a' => {
                mods |= M::CONTROL;
                K::Char((c as u8 - 1 + b'a') as char)
            }
            _ if c.is_control() => return,
            _ => K::Char(c),
        };
        emit(key(code, mods));
    }
}

fn sequence(args: &str, end: char) -> Option<Event> {
    if let Some(mouse) = args.strip_prefix('<') {
        let mut parts = mouse.split(';');
        let flags = parts.next()?.parse::<u8>().ok()?;
        let column = parts.next()?.parse::<u16>().ok()?.checked_sub(1)?;
        let row = parts.next()?.parse::<u16>().ok()?.checked_sub(1)?;
        let button = match flags & 3 {
            0 => MouseButton::Left,
            1 => MouseButton::Middle,
            _ => MouseButton::Right,
        };
        let kind = match (end, flags & !28) {
            ('M', 64) => MouseEventKind::ScrollUp,
            ('M', 65) => MouseEventKind::ScrollDown,
            ('M', 35) => MouseEventKind::Moved,
            ('M', 32..=34) => MouseEventKind::Drag(button),
            ('M', 0..=2) => MouseEventKind::Down(button),
            ('m', _) => MouseEventKind::Up(button),
            _ => return None,
        };
        return Some(Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: modifiers(flags >> 2),
        }));
    }
    let (n, mods) = match args.split_once(';') {
        Some((n, m)) => (n, modifiers(m.parse::<u8>().ok()?.checked_sub(1)?)),
        None => (args, M::NONE),
    };
    let code = match end {
        'A' => K::Up,
        'B' => K::Down,
        'C' => K::Right,
        'D' => K::Left,
        'H' => K::Home,
        'F' => K::End,
        'Z' => return Some(key(K::BackTab, M::SHIFT)),
        'P'..='S' => K::F(end as u8 - b'P' + 1),
        '~' => match n.parse::<u8>().ok()? {
            1 | 7 => K::Home,
            2 => K::Insert,
            3 => K::Delete,
            4 | 8 => K::End,
            5 => K::PageUp,
            6 => K::PageDown,
            f @ 11..=15 => K::F(f - 10),
            f @ 17..=21 => K::F(f - 11),
            f @ 23..=24 => K::F(f - 12),
            _ => return None,
        },
        _ => return None,
    };
    Some(key(code, mods))
}

fn modifiers(bits: u8) -> M {
    let mut mods = M::NONE;
    if bits & 1 != 0 {
        mods |= M::SHIFT;
    }
    if bits & 2 != 0 {
        mods |= M::ALT;
    }
    if bits & 4 != 0 {
        mods |= M::CONTROL;
    }
    mods
}

#[test]
fn only_the_explicit_return_after_a_paste_is_a_key() {
    let mut parser = Parser::default();
    let events = std::cell::RefCell::new(Vec::new());
    let text = "/exit\r\n\t中\n\x03\x1b[A\r";
    for part in ["\x1b[20", "0~", text, "\x1b[2", "01~", "\r"] {
        for c in part.chars() {
            parser.push(c, |event| events.borrow_mut().push(event));
        }
    }
    assert_eq!(
        events.into_inner(),
        [Event::Paste(text.into()), key(K::Enter, M::NONE)]
    );
}
