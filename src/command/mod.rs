pub mod item;
pub mod memory;
#[cfg(feature = "terminal-ui")]
mod prompt;
pub mod registry;
pub mod world;
use async_channel::{Receiver, Sender};
use std::io::{self, BufRead, Write};

/// The lines entered in the server's console. Dropping it gives the terminal
/// back.
pub struct CommandConsole {
    receiver: Receiver<String>,
}

impl CommandConsole {
    pub fn start() -> Self {
        let (sender, receiver) = async_channel::unbounded();
        std::thread::Builder::new()
            .name("flux-console".into())
            .spawn(move || read_console(sender))
            .expect("spawn Flux console reader");
        Self { receiver }
    }

    pub async fn next(&self) -> Option<String> {
        self.receiver.recv().await.ok()
    }
}

#[cfg(feature = "terminal-ui")]
impl Drop for CommandConsole {
    fn drop(&mut self) { prompt::close(); }
}

/// Writes log lines to the console, above the line being typed. An event is
/// handed over whole.
#[derive(Default)]
pub struct ConsoleOutput(Vec<u8>);

impl Write for ConsoleOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

impl Drop for ConsoleOutput {
    fn drop(&mut self) {
        if self.0.is_empty() { return; }
        #[cfg(feature = "terminal-ui")]
        let _ = prompt::print(&self.0);
        #[cfg(not(feature = "terminal-ui"))]
        let _ = io::stdout().lock().write_all(&self.0);
    }
}

fn read_console(sender: Sender<String>) {
    #[cfg(feature = "terminal-ui")]
    if prompt::open() {
        loop {
            match prompt::read() {
                Ok(Some(line)) => if crate::runtime::send_blocking(&sender, line).is_err() { break; },
                // Ending the lines stops the server, as Ctrl+C should.
                Ok(None) => break,
                Err(error) => {
                    prompt::close();
                    tracing::error!(%error, "console input failed");
                    break;
                }
            }
        }
        return;
    }
    let stdin = io::stdin();
    for line in stdin.lock().lines() {
        match line {
            Ok(line) => {
                if crate::runtime::send_blocking(&sender, line).is_err() {
                    break;
                }
            }
            Err(error) => {
                tracing::error!(%error, "console input failed");
                break;
            }
        }
    }
}
