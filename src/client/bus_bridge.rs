//! Test tool (`--bus-bridge`, debug feature): runs Flux the way a host
//! program does (`client`) and hands every TCP connection to the core over
//! the in-process bus. The headless Vanilla bot then plays its scenarios
//! against exactly what singleplayer uses.

use crate::network::protocol::{encode_group, FrameDecoder, PacketGroup, PacketType};
use crate::{config::FluxConfig, client::{self, CoreOptions, EmbeddedFlux, LocalClient}};
use anyhow::{Context, Result};
use std::{
    io::{BufRead, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

const LIMIT: usize = 64 << 20;

pub fn run(config_path: &Path) -> Result<()> {
    let given = FluxConfig::load(config_path)?;
    let directory = config_path.parent().context("config folder")?.to_path_buf();
    std::fs::create_dir_all(directory.join("config"))?;
    std::fs::copy(config_path, directory.join("config").join("flux.toml"))?;
    let core = Arc::new(client::start(CoreOptions {
        directory,
        assets: given.filesystem.asset_roots(),
        path_ignore: None,
        digest_ignore: None,
    })?);
    // The harness waits for the port, so open it only once players can join.
    core.max_clients();
    let listener = TcpListener::bind(&given.network.bind)?;
    let players = Arc::new(Mutex::new(0usize));
    let accepting = core.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (core, players) = (accepting.clone(), players.clone());
            std::thread::spawn(move || {
                if let Err(error) = serve(stream, &core, &players) {
                    tracing::warn!(error = %format!("{error:#}"), "bus bridge connection ended");
                }
            });
        }
    });
    for line in std::io::stdin().lock().lines() {
        if line?.trim() == "stop" { break; }
    }
    core.stop();
    Ok(())
}

fn serve(mut stream: TcpStream, core: &EmbeddedFlux, players: &Mutex<usize>) -> Result<()> {
    stream.set_nodelay(true)?;
    // The harness probes the port without sending anything.
    if stream.peek(&mut [0u8; 1])? == 0 { return Ok(()); }
    let client = {
        let mut players = players.lock().unwrap_or_else(|poison| poison.into_inner());
        let client = core.connect()?;
        *players += 1;
        client
    };
    let result = carry(&mut stream, &client);
    drop(client);
    let mut players = players.lock().unwrap_or_else(|poison| poison.into_inner());
    *players -= 1;
    // The last player is back at the title screen.
    if *players == 0 { core.leave()?; }
    result
}

fn carry(stream: &mut TcpStream, client: &LocalClient) -> Result<()> {
    let mut incoming = stream.try_clone()?;
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || -> Result<()> {
            let mut decoder = FrameDecoder::new(LIMIT, LIMIT);
            let mut buffer = vec![0u8; 65536];
            loop {
                let amount = incoming.read(&mut buffer)?;
                if amount == 0 { return Ok(()); }
                decoder.push(&buffer[..amount])?;
                while let Some(group) = decoder.next_group()? {
                    client.send(group.packet_type.as_u8(), group.payload)?;
                }
            }
        });
        let mut write = || -> Result<()> {
            // As the client does: look for packets once per frame or less.
            while client.is_open() && !reader.is_finished() {
                while let Some((packet_type, payload)) = client.try_receive() {
                    let group = PacketGroup { packet_type: PacketType::from_u8(packet_type)?, payload };
                    stream.write_all(&encode_group(&group, LIMIT, LIMIT)?)?;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        };
        let written = write();
        let _ = stream.shutdown(std::net::Shutdown::Both);
        let read = reader.join().map_err(|_| anyhow::anyhow!("bridge reader panicked"))?;
        written.and(read)
    })
}
