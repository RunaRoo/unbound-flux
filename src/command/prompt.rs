//! The input line of the terminal console.
//!
//! One place owns the bottom line of the terminal: log lines are printed
//! above it and it is drawn again after them, so output never lands in the
//! middle of what is being typed. Without a terminal on both ends (a service,
//! a pipe, the desktop GUI) nothing of this is used and lines are read plainly.

use super::registry;
use crossterm::{
    cursor::MoveToColumn,
    event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    queue,
    style::Print,
    terminal::{self, Clear, ClearType},
};
use std::{
    io::{self, IsTerminal, Write},
    sync::Mutex,
};

const PROMPT: &str = "> ";
const HISTORY: usize = 200;

/// The line on screen; None while the terminal is a plain one.
static LINE: Mutex<Option<InputLine>> = Mutex::new(None);

fn line() -> std::sync::MutexGuard<'static, Option<InputLine>> {
    LINE.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Take over the bottom line. False without a terminal.
pub fn open() -> bool {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() || terminal::enable_raw_mode().is_err() { return false; }
    let mut line = line();
    let _ = line.insert(InputLine::default()).draw(&mut io::stdout().lock());
    true
}

/// Give the terminal back as it was.
pub fn close() {
    if line().take().is_none() { return; }
    let mut out = io::stdout().lock();
    let _ = queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine));
    let _ = out.flush();
    let _ = terminal::disable_raw_mode();
}

/// Print whole lines of output above the input line.
pub fn print(bytes: &[u8]) -> io::Result<()> {
    let line = line();
    let mut out = io::stdout().lock();
    let Some(line) = line.as_ref() else { return out.write_all(bytes); };
    queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine))?;
    // A raw terminal does not return the carriage by itself.
    for text in bytes.split_inclusive(|byte| *byte == b'\n') {
        let text = text.strip_suffix(b"\n").unwrap_or(text);
        out.write_all(text)?;
        out.write_all(b"\r\n")?;
    }
    line.draw(&mut out)
}

/// The next entered line; None when the console is closed or Ctrl+C is
/// pressed (a raw terminal sends it as a key).
pub fn read() -> io::Result<Option<String>> {
    loop {
        let event = event::read()?;
        let mut guard = line();
        let Some(line) = guard.as_mut() else { return Ok(None); };
        let outcome = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => line.key(key),
            Event::Paste(text) => { line.insert(&text); Outcome::Changed }
            Event::Resize(..) => Outcome::Changed,
            _ => continue,
        };
        match outcome {
            Outcome::Interrupt => return Ok(None),
            Outcome::Entered(text) => {
                drop(guard);
                print(format!("{PROMPT}{text}").as_bytes())?;
                return Ok(Some(text));
            }
            Outcome::Choices(names) => {
                drop(guard);
                print(names.join("  ").as_bytes())?;
            }
            Outcome::Clear => {
                let mut out = io::stdout().lock();
                queue!(out, Clear(ClearType::All), crossterm::cursor::MoveTo(0, 0))?;
                line.draw(&mut out)?;
            }
            Outcome::Changed => line.draw(&mut io::stdout().lock())?,
        }
    }
}

#[derive(Debug, PartialEq)]
enum Outcome { Changed, Entered(String), Choices(Vec<String>), Clear, Interrupt }

#[derive(Default)]
struct InputLine {
    text: Vec<char>,
    /// Characters before the cursor.
    cursor: usize,
    history: Vec<String>,
    /// The history entry on screen, and the unfinished line it replaced.
    recalled: Option<(usize, Vec<char>)>,
}

impl InputLine {
    fn draw(&self, out: &mut impl Write) -> io::Result<()> {
        let width = terminal::size().map_or(80, |(width, _)| usize::from(width));
        let (shown, column) = self.window(width.saturating_sub(PROMPT.len() + 1).max(1));
        queue!(out, MoveToColumn(0), Clear(ClearType::CurrentLine), Print(PROMPT), Print(shown),
            MoveToColumn((PROMPT.len() + column) as u16))?;
        out.flush()
    }

    /// The part of the text that fits `room`, and the cursor within it.
    fn window(&self, room: usize) -> (String, usize) {
        let start = self.cursor.saturating_sub(room);
        (self.text.iter().skip(start).take(room).collect(), self.cursor - start)
    }

    fn insert(&mut self, text: &str) {
        for character in text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control()) {
            self.text.insert(self.cursor, character);
            self.cursor += 1;
        }
    }

    fn set(&mut self, text: Vec<char>) {
        self.cursor = text.len();
        self.text = text;
    }

    fn key(&mut self, key: KeyEvent) -> Outcome {
        // AltGr arrives as Ctrl+Alt and types a character.
        let control = key.modifiers.contains(KeyModifiers::CONTROL) && !key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('c') if control => return Outcome::Interrupt,
            KeyCode::Char('l') if control => return Outcome::Clear,
            KeyCode::Char('u') if control => { self.text.drain(..self.cursor); self.cursor = 0; }
            KeyCode::Char('w') if control => {
                let start = self.word_start();
                self.text.drain(start..self.cursor);
                self.cursor = start;
            }
            KeyCode::Char(_) if control => {}
            KeyCode::Char(character) => self.insert(character.encode_utf8(&mut [0; 4])),
            KeyCode::Enter => {
                let text = std::mem::take(&mut self.text).into_iter().collect::<String>();
                self.cursor = 0;
                self.recalled = None;
                if !text.trim().is_empty() && self.history.last() != Some(&text) {
                    if self.history.len() == HISTORY { self.history.remove(0); }
                    self.history.push(text.clone());
                }
                return Outcome::Entered(text);
            }
            KeyCode::Backspace if self.cursor > 0 => { self.cursor -= 1; self.text.remove(self.cursor); }
            KeyCode::Delete if self.cursor < self.text.len() => { self.text.remove(self.cursor); }
            KeyCode::Left if control => self.cursor = self.word_start(),
            KeyCode::Right if control => {
                let rest = &self.text[self.cursor..];
                let word = rest.iter().take_while(|c| **c != ' ').count();
                self.cursor += word + rest[word..].iter().take_while(|c| **c == ' ').count();
            }
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.text.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Esc => { self.set(Vec::new()); self.recalled = None; }
            KeyCode::Up => self.recall_older(),
            KeyCode::Down => self.recall_newer(),
            KeyCode::Tab => return self.complete(),
            _ => {}
        }
        Outcome::Changed
    }

    fn word_start(&self) -> usize {
        let before = &self.text[..self.cursor];
        let trimmed = before.iter().rposition(|c| *c != ' ').map_or(0, |last| last + 1);
        before[..trimmed].iter().rposition(|c| *c == ' ').map_or(0, |space| space + 1)
    }

    fn recall_older(&mut self) {
        let index = match &self.recalled {
            Some((0, _)) => return,
            Some((index, _)) => index - 1,
            None if self.history.is_empty() => return,
            None => self.history.len() - 1,
        };
        let unfinished = self.recalled.take().map_or_else(|| self.text.clone(), |(_, unfinished)| unfinished);
        self.recalled = Some((index, unfinished));
        self.set(self.history[index].chars().collect());
    }

    fn recall_newer(&mut self) {
        let Some((index, unfinished)) = self.recalled.take() else { return; };
        if let Some(newer) = self.history.get(index + 1) {
            self.set(newer.chars().collect());
            self.recalled = Some((index + 1, unfinished));
        } else {
            self.set(unfinished);
        }
    }

    /// Complete the command or subcommand the cursor stands in, as far as
    /// the names known to the console agree.
    fn complete(&mut self) -> Outcome {
        let before = self.text[..self.cursor].iter().collect::<String>();
        let typed = before.trim_start().trim_start_matches('/').to_ascii_lowercase();
        let names = match typed.split_once(' ') {
            None => registry::all().iter().filter(|spec| spec.surface.admits_console()).map(|spec| spec.name).collect::<Vec<_>>(),
            Some((command, _)) => registry::find(command).filter(|spec| spec.surface.admits_console())
                .map(|spec| spec.subcommands.iter().map(|subcommand| subcommand.path).collect()).unwrap_or_default(),
        };
        let start = typed.split_once(' ').map_or(typed.as_str(), |(_, rest)| rest.trim_start());
        let mut matches = names.into_iter().filter(|name| name.starts_with(start)).collect::<Vec<_>>();
        matches.sort_unstable();
        matches.dedup();
        let Some(first) = matches.first().copied() else { return Outcome::Changed; };
        let common = matches.iter().fold(first.len(), |length, name| {
            first.bytes().zip(name.bytes()).take(length).take_while(|(a, b)| a == b).count()
        });
        if matches.len() > 1 && common == start.len() {
            return Outcome::Choices(matches.into_iter().map(str::to_owned).collect());
        }
        self.insert(&first[start.len()..common]);
        if matches.len() == 1 && self.cursor == self.text.len() { self.insert(" "); }
        Outcome::Changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(line: &mut InputLine, code: KeyCode) -> Outcome { line.key(KeyEvent::new(code, KeyModifiers::NONE)) }
    fn type_text(line: &mut InputLine, text: &str) { for c in text.chars() { press(line, KeyCode::Char(c)); } }
    fn text(line: &InputLine) -> String { line.text.iter().collect() }

    #[test]
    fn keys_edit_at_the_cursor() {
        let mut line = InputLine::default();
        type_text(&mut line, "say helo");
        press(&mut line, KeyCode::Left);
        type_text(&mut line, "l");
        assert_eq!((text(&line).as_str(), line.cursor), ("say hello", 8));
        line.key(KeyEvent::new(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(text(&line), "say o");
        // AltGr+Q on a Turkish keyboard.
        line.key(KeyEvent::new(KeyCode::Char('@'), KeyModifiers::CONTROL | KeyModifiers::ALT));
        assert_eq!(text(&line), "say @o");
        assert_eq!(line.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)), Outcome::Interrupt);
    }

    #[test]
    fn a_long_line_scrolls_with_the_cursor() {
        let mut line = InputLine::default();
        type_text(&mut line, "0123456789");
        assert_eq!(line.window(4), ("6789".to_owned(), 4));
        press(&mut line, KeyCode::Home);
        assert_eq!(line.window(4), ("0123".to_owned(), 0));
    }

    #[test]
    fn history_returns_to_the_unfinished_line() {
        let mut line = InputLine::default();
        for command in ["status", "save", "save"] {
            type_text(&mut line, command);
            assert_eq!(press(&mut line, KeyCode::Enter), Outcome::Entered(command.to_owned()));
        }
        type_text(&mut line, "sa");
        press(&mut line, KeyCode::Up);
        assert_eq!(text(&line), "save");
        press(&mut line, KeyCode::Up);
        press(&mut line, KeyCode::Up);
        assert_eq!(text(&line), "status");
        press(&mut line, KeyCode::Down);
        press(&mut line, KeyCode::Down);
        assert_eq!(text(&line), "sa");
    }

    #[test]
    fn tab_completes_commands_and_subcommands() {
        let mut line = InputLine::default();
        type_text(&mut line, "reb");
        press(&mut line, KeyCode::Tab);
        assert_eq!(text(&line), "reboot ");
        press(&mut line, KeyCode::Esc);
        type_text(&mut line, "sysreport mem");
        press(&mut line, KeyCode::Tab);
        assert_eq!(text(&line), "sysreport memory ");
        press(&mut line, KeyCode::Esc);
        type_text(&mut line, "sa");
        assert_eq!(press(&mut line, KeyCode::Tab), Outcome::Choices(vec!["save".into(), "say".into()]));
    }
}
