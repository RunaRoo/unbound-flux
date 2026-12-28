//! Bounded authenticated RCON using the same Rust command host as the console.
use crate::{config::RconConfig, runtime};
use anyhow::{Context, Result, bail};
use futures_lite::{
    future,
    io::{AsyncReadExt, AsyncWriteExt, BufReader},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
type Host = Arc<dyn Fn(&str) -> Result<String> + Send + Sync>;
pub struct PureRcon {
    pub address: std::net::SocketAddr,
    shutdown: async_channel::Sender<()>,
    done: async_channel::Receiver<()>,
}
impl PureRcon {
    pub async fn start(config: RconConfig, host: Host) -> Result<Self> {
        if config.token.len() < 12 || config.token == "change-me" || config.max_connections == 0 {
            bail!("RCON requires a token of at least 12 bytes and a positive connection limit");
        }
        let listener = crate::network::transport::TcpListener::bind(&config.bind)
            .await
            .context("bind Rust RCON")?;
        let address = listener.local_addr()?;
        tracing::info!(%address,principal="rcon-root","Rust RCON listener started");
        let (shutdown, rx) = async_channel::bounded(1);
        let (done_tx, done) = async_channel::bounded(1);
        runtime::spawn_detached(async move {
            let count = Arc::new(AtomicUsize::new(0));
            let (closed, close_rx) = async_channel::bounded::<()>(1);
            loop {
                let event = future::race(async { Some(listener.accept().await) }, async {
                    let _ = rx.recv().await;
                    None
                })
                .await;
                let Some(event) = event else {
                    break;
                };
                match event {
                    Ok((stream, remote)) => {
                        if count.fetch_add(1, Ordering::SeqCst) >= config.max_connections {
                            count.fetch_sub(1, Ordering::SeqCst);
                            continue;
                        }
                        let count = count.clone();
                        let token = config.token.clone();
                        let host = host.clone();
                        let shutdown = close_rx.clone();
                        runtime::spawn_detached(async move {
                            let result = future::race(connection(stream, &token, host), async {
                                let _ = shutdown.recv().await;
                                Ok(())
                            })
                            .await;
                            if let Err(e) = result {
                                tracing::debug!(%remote,error=%e,"Rust RCON connection closed");
                            }
                            count.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                    Err(e) => tracing::warn!(error=%e,"Rust RCON accept failed"),
                }
            }
            drop(closed);
            while count.load(Ordering::SeqCst) > 0 {
                runtime::sleep(Duration::from_millis(10)).await;
            }
            let _ = done_tx.send(()).await;
        });
        Ok(Self {
            address,
            shutdown,
            done,
        })
    }
    pub async fn shutdown(self) {
        let _ = self.shutdown.try_send(());
        let _ = self.done.recv().await;
    }
}
async fn line(
    reader: &mut BufReader<crate::network::transport::TcpStream>,
    seconds: u64,
) -> Result<Option<String>> {
    future::race(
        async {
            let mut bytes = Vec::new();
            let mut byte = [0];
            loop {
                if reader.read(&mut byte).await? == 0 {
                    if bytes.is_empty() {
                        return Ok(None);
                    }
                    bail!("truncated RCON line");
                }
                if byte[0] == b'\n' {
                    return Ok(Some(
                        String::from_utf8(bytes)?.trim_end_matches('\r').into(),
                    ));
                }
                if bytes.len() == 4096 {
                    bail!("RCON line exceeds 4096 bytes");
                }
                bytes.push(byte[0]);
            }
        },
        async {
            runtime::sleep(Duration::from_secs(seconds)).await;
            bail!("RCON read timeout")
        },
    )
    .await
}
async fn connection(stream: crate::network::transport::TcpStream, token: &str, host: Host) -> Result<()> {
    let mut writer = stream.clone();
    let mut reader = BufReader::new(stream);
    writer.write_all(b"Flux RCON 1\nAUTH <token>\n").await?;
    let supplied = line(&mut reader, 15).await?.context("missing AUTH")?;
    let expected = crate::network::access::challenge_hash(token, "", &[]);
    let actual = crate::network::access::challenge_hash(
        supplied.strip_prefix("AUTH ").unwrap_or(""),
        "",
        &[],
    );
    if !crate::network::access::digest_equal(&expected, &actual) {
        writer.write_all(b"ERR authentication failed\n").await?;
        return Ok(());
    }
    writer.write_all(b"OK authenticated as root\n").await?;
    while let Some(command) = line(&mut reader, 300).await? {
        if command.trim().is_empty() {
            continue;
        }
        let response = match host(&command) {
            Ok(v) => format!("{v}\nOK\n"),
            Err(e) => format!("ERR {e}\n"),
        };
        future::race(
            async {
                writer
                    .write_all(response.as_bytes())
                    .await
                    .map_err(anyhow::Error::from)
            },
            async {
                runtime::sleep(Duration::from_secs(15)).await;
                bail!("RCON write timeout")
            },
        )
        .await?;
    }
    Ok(())
}

#[cfg(all(test, not(feature = "jvm-dist")))]
mod tests {
    use super::*;
    #[test]
    fn socket_authentication_precedes_all_commands_and_oversized_auth_is_closed() {
        runtime::run(async {
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let cfg = RconConfig {
                bind: "127.0.0.1:0".into(),
                token: "correct-secret-token".into(),
                max_connections: 8,
                ..RconConfig::default()
            };
            let server = PureRcon::start(
                cfg,
                Arc::new(move |line| {
                    count.fetch_add(1, Ordering::SeqCst);
                    Ok(format!("executed:{line}"))
                }),
            )
            .await?;
            let bad = crate::network::transport::TcpStream::connect(server.address).await?;
            let mut bad_write = bad.clone();
            let mut bad_read = BufReader::new(bad);
            assert_eq!(
                line(&mut bad_read, 5).await?.as_deref(),
                Some("Flux RCON 1")
            );
            let _ = line(&mut bad_read, 5).await?;
            bad_write.write_all(b"AUTH wrong\n").await?;
            assert_eq!(
                line(&mut bad_read, 5).await?.as_deref(),
                Some("ERR authentication failed")
            );
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            drop(bad_write);
            drop(bad_read);
            let stream = crate::network::transport::TcpStream::connect(server.address).await?;
            let mut write = stream.clone();
            let mut read = BufReader::new(stream);
            let _ = line(&mut read, 5).await?;
            let _ = line(&mut read, 5).await?;
            write.write_all(b"AUTH correct-secret-token\n").await?;
            assert_eq!(
                line(&mut read, 5).await?.as_deref(),
                Some("OK authenticated as root")
            );
            write.write_all(b"list players\n").await?;
            assert_eq!(
                line(&mut read, 5).await?.as_deref(),
                Some("executed:list players")
            );
            assert_eq!(line(&mut read, 5).await?.as_deref(), Some("OK"));
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            drop(write);
            drop(read);
            let stream = crate::network::transport::TcpStream::connect(server.address).await?;
            let mut write = stream.clone();
            let mut read = BufReader::new(stream);
            let _ = line(&mut read, 5).await?;
            let _ = line(&mut read, 5).await?;
            write.write_all(&vec![b'x'; 4097]).await?;
            assert!(line(&mut read, 5).await?.is_none());
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            drop(write);
            drop(read);
            server.shutdown().await;
            Ok(())
        })
        .unwrap();
    }
}
