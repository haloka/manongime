use std::error::Error;
use std::io::{self, Write};
use std::thread;
use std::time::Duration;

use ime_ipc_protocol::{
    Frame, Health, Hello, HelloAck, MAX_FRAME_BYTES, MessageKind, PROTOCOL_MINOR, RequestSequence,
};
use ime_ipc_windows::{ClientIdentity, PipeServer, random_session_nonce};
use windows::Win32::System::Threading::GetCurrentProcessId;

const FAULT_BUILD_ID: [u8; 16] = *b"CNIME-M03-FAULT1";
const UPGRADE_BUILD_ID: [u8; 16] = *b"CNIME-M03-UPGRD1";

fn main() {
    if let Err(error) = run() {
        eprintln!("cnime-ipc-fault-host error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let options = Options::parse(std::env::args().skip(1))?;
    let mut server = PipeServer::create_current_user()?;
    println!(
        "ready pipe={} session={} mode={} connections={} linger_ms={}",
        server.endpoint().pipe_name,
        server.endpoint().session_id,
        options.mode.as_str(),
        options.connections,
        options.linger.as_millis()
    );
    io::stdout().flush()?;

    for connection_index in 0..options.connections {
        let client = server.accept(options.accept_timeout)?;
        let hello = read_hello(&server, &client, options.io_timeout)?;
        let nonce = random_session_nonce()?;
        let ack_frame = make_ack(
            &server,
            &hello,
            nonce,
            if options.mode == FaultMode::UpgradeDisconnect {
                UPGRADE_BUILD_ID
            } else {
                FAULT_BUILD_ID
            },
            if options.mode == FaultMode::BadServerPid {
                u32::MAX
            } else {
                // SAFETY: this Win32 function has no pointer preconditions.
                unsafe { GetCurrentProcessId() }
            },
        )?;

        if options.mode.is_invalid_hello_ack() {
            let mut bytes = ack_frame.encode()?;
            options.mode.corrupt_hello_ack(&mut bytes);
            server.write_raw_for_fault_injection(&bytes, options.io_timeout)?;
            println!(
                "connection={} client_pid={} injected={} phase=hello_ack",
                connection_index + 1,
                client.process_id,
                options.mode.as_str()
            );
            io::stdout().flush()?;
            let _ = server.disconnect();
            continue;
        }

        server.write_frame(&ack_frame, options.io_timeout)?;
        match options.mode {
            FaultMode::CloseAfterAck => {
                println!(
                    "connection={} client_pid={} injected=close_after_ack",
                    connection_index + 1,
                    client.process_id
                );
                io::stdout().flush()?;
            }
            FaultMode::BadServerPid => {
                println!(
                    "connection={} client_pid={} injected=bad_server_pid",
                    connection_index + 1,
                    client.process_id
                );
                io::stdout().flush()?;
            }
            FaultMode::SlowHealth => {
                let (request, health) = read_health(&server, nonce, options.io_timeout)?;
                println!(
                    "connection={} client_pid={} injected=slow_health delay_ms={}",
                    connection_index + 1,
                    client.process_id,
                    options.delay.as_millis()
                );
                io::stdout().flush()?;
                thread::sleep(options.delay);
                let response = health_ack(&request, health, nonce)?;
                let _ = server.write_frame(&response, options.io_timeout);
            }
            FaultMode::BadHealthPayload => {
                let (request, _) = read_health(&server, nonce, options.io_timeout)?;
                let response = Frame::new(
                    MessageKind::HealthAck,
                    vec![0_u8; Health::PAYLOAD_BYTES - 1],
                    nonce,
                    request.header.request_id,
                    request.header.context_id,
                    request.header.generation,
                )?;
                server.write_frame(&response, options.io_timeout)?;
                println!(
                    "connection={} client_pid={} injected=bad_health_payload",
                    connection_index + 1,
                    client.process_id
                );
                io::stdout().flush()?;
            }
            FaultMode::ReplayHealth => {
                let (first, first_health) = read_health(&server, nonce, options.io_timeout)?;
                let replay = health_ack(&first, first_health, nonce)?;
                server.write_frame(&replay, options.io_timeout)?;
                let (_second, _) = read_health(&server, nonce, options.io_timeout)?;
                server.write_frame(&replay, options.io_timeout)?;
                println!(
                    "connection={} client_pid={} injected=replay_health request_id={}",
                    connection_index + 1,
                    client.process_id,
                    first.header.request_id
                );
                io::stdout().flush()?;
            }
            FaultMode::AbortOnHealth => {
                let (request, _) = read_health(&server, nonce, options.io_timeout)?;
                println!(
                    "connection={} client_pid={} injected=abort_on_health request_id={}",
                    connection_index + 1,
                    client.process_id,
                    request.header.request_id
                );
                io::stdout().flush()?;
                std::process::abort();
            }
            FaultMode::UpgradeDisconnect => {
                let (request, _) = read_health(&server, nonce, options.io_timeout)?;
                println!(
                    "connection={} client_pid={} injected=upgrade_disconnect request_id={}",
                    connection_index + 1,
                    client.process_id,
                    request.header.request_id
                );
                io::stdout().flush()?;
            }
            FaultMode::BadMagic
            | FaultMode::BadMajor
            | FaultMode::UnknownKind
            | FaultMode::BadFlags => unreachable!("handled before normal HelloAck"),
        }
        let _ = server.disconnect();
    }
    if !options.linger.is_zero() {
        thread::sleep(options.linger);
    }
    println!("status=completed mode={}", options.mode.as_str());
    Ok(())
}

fn read_hello(
    server: &PipeServer,
    client: &ClientIdentity,
    timeout: Duration,
) -> Result<Hello, Box<dyn Error>> {
    let frame = server.read_frame(timeout)?;
    if frame.header.kind != MessageKind::Hello
        || frame.header.session_nonce != 0
        || frame.header.request_id != 0
        || frame.header.context_id != 0
        || frame.header.generation != 0
    {
        return Err("invalid Hello frame header".into());
    }
    let hello = Hello::decode(&frame.payload)?;
    if hello.process_id != client.process_id || hello.session_id != client.session_id {
        return Err("Hello identity does not match kernel pipe identity".into());
    }
    Ok(hello)
}

fn make_ack(
    server: &PipeServer,
    hello: &Hello,
    nonce: u64,
    build_id: [u8; 16],
    process_id: u32,
) -> Result<Frame, Box<dyn Error>> {
    let ack = HelloAck {
        status: 0,
        selected_minor: PROTOCOL_MINOR,
        max_frame_bytes: hello.max_frame_bytes.min(MAX_FRAME_BYTES as u32),
        capabilities: hello.capabilities,
        session_nonce: nonce,
        process_id,
        session_id: server.endpoint().session_id,
        build_id,
        engine_generation_id: None,
    };
    Ok(Frame::new(
        MessageKind::HelloAck,
        ack.encode()?.to_vec(),
        nonce,
        0,
        0,
        0,
    )?)
}

fn read_health(
    server: &PipeServer,
    nonce: u64,
    timeout: Duration,
) -> Result<(Frame, Health), Box<dyn Error>> {
    let frame = server.read_frame(timeout)?;
    let mut sequence = RequestSequence::new(nonce)?;
    sequence.accept(&frame.header)?;
    if frame.header.kind != MessageKind::Health {
        return Err("expected Health request".into());
    }
    let health = Health::decode(&frame.payload)?;
    Ok((frame, health))
}

fn health_ack(request: &Frame, health: Health, nonce: u64) -> Result<Frame, Box<dyn Error>> {
    Ok(Frame::new(
        MessageKind::HealthAck,
        health.encode().to_vec(),
        nonce,
        request.header.request_id,
        request.header.context_id,
        request.header.generation,
    )?)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FaultMode {
    BadMagic,
    BadMajor,
    UnknownKind,
    BadFlags,
    CloseAfterAck,
    BadServerPid,
    SlowHealth,
    BadHealthPayload,
    ReplayHealth,
    AbortOnHealth,
    UpgradeDisconnect,
}

impl FaultMode {
    fn parse(value: &str) -> Result<Self, Box<dyn Error>> {
        match value {
            "bad-magic" => Ok(Self::BadMagic),
            "bad-major" => Ok(Self::BadMajor),
            "unknown-kind" => Ok(Self::UnknownKind),
            "bad-flags" => Ok(Self::BadFlags),
            "close-after-ack" => Ok(Self::CloseAfterAck),
            "bad-server-pid" => Ok(Self::BadServerPid),
            "slow-health" => Ok(Self::SlowHealth),
            "bad-health-payload" => Ok(Self::BadHealthPayload),
            "replay-health" => Ok(Self::ReplayHealth),
            "abort-on-health" => Ok(Self::AbortOnHealth),
            "upgrade-disconnect" => Ok(Self::UpgradeDisconnect),
            _ => Err(format!("unknown fault mode: {value}").into()),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::BadMagic => "bad-magic",
            Self::BadMajor => "bad-major",
            Self::UnknownKind => "unknown-kind",
            Self::BadFlags => "bad-flags",
            Self::CloseAfterAck => "close-after-ack",
            Self::BadServerPid => "bad-server-pid",
            Self::SlowHealth => "slow-health",
            Self::BadHealthPayload => "bad-health-payload",
            Self::ReplayHealth => "replay-health",
            Self::AbortOnHealth => "abort-on-health",
            Self::UpgradeDisconnect => "upgrade-disconnect",
        }
    }

    const fn is_invalid_hello_ack(self) -> bool {
        matches!(
            self,
            Self::BadMagic | Self::BadMajor | Self::UnknownKind | Self::BadFlags
        )
    }

    fn corrupt_hello_ack(self, bytes: &mut [u8]) {
        match self {
            Self::BadMagic => bytes[0] = b'X',
            Self::BadMajor => bytes[4..6].copy_from_slice(&2_u16.to_le_bytes()),
            Self::UnknownKind => bytes[8..10].copy_from_slice(&999_u16.to_le_bytes()),
            Self::BadFlags => bytes[10..12].copy_from_slice(&1_u16.to_le_bytes()),
            _ => unreachable!("only invalid HelloAck modes corrupt bytes"),
        }
    }
}

struct Options {
    mode: FaultMode,
    connections: u32,
    accept_timeout: Duration,
    io_timeout: Duration,
    delay: Duration,
    linger: Duration,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut mode = None;
        let mut connections = 1_u32;
        let mut accept_timeout = Duration::from_secs(10);
        let mut io_timeout = Duration::from_millis(500);
        let mut delay = Duration::from_millis(100);
        let mut linger = Duration::ZERO;
        while let Some(argument) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("missing value for {argument}"))?;
            match argument.as_str() {
                "--mode" => mode = Some(FaultMode::parse(&value)?),
                "--connections" => connections = value.parse()?,
                "--accept-timeout-ms" => accept_timeout = Duration::from_millis(value.parse()?),
                "--io-timeout-ms" => io_timeout = Duration::from_millis(value.parse()?),
                "--delay-ms" => delay = Duration::from_millis(value.parse()?),
                "--linger-ms" => linger = Duration::from_millis(value.parse()?),
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        if connections == 0 {
            return Err("--connections must be positive".into());
        }
        Ok(Self {
            mode: mode.ok_or("--mode is required")?,
            connections,
            accept_timeout,
            io_timeout,
            delay,
            linger,
        })
    }
}
