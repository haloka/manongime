use std::error::Error;
use std::time::{Duration, Instant};

use ime_ipc_protocol::{
    Frame, Health, Hello, HelloAck, MAX_FRAME_BYTES, MessageKind, PROTOCOL_MINOR,
};
use ime_ipc_windows::PipeClient;
use windows::Win32::System::Threading::GetCurrentProcessId;

const PROBE_BUILD_ID: [u8; 16] = *b"CNIME-M03-PROBE1";

fn main() {
    if let Err(error) = run() {
        eprintln!("cnime-ipc-probe error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let options = Options::parse(std::env::args().skip(1))?;
    let client = PipeClient::connect_current_user(options.connect_timeout)?;
    let endpoint = client.endpoint().clone();
    let hello = Hello {
        max_frame_bytes: MAX_FRAME_BYTES as u32,
        capabilities: 1,
        // SAFETY: this Win32 function has no pointer preconditions.
        process_id: unsafe { GetCurrentProcessId() },
        session_id: endpoint.session_id,
        build_id: PROBE_BUILD_ID,
    };
    let hello_frame = Frame::new(MessageKind::Hello, hello.encode()?.to_vec(), 0, 0, 0, 0)?;
    client.write_frame(&hello_frame, options.io_timeout)?;
    let ack_frame = client.read_frame(options.io_timeout)?;
    if ack_frame.header.kind != MessageKind::HelloAck || ack_frame.header.request_id != 0 {
        return Err("invalid HelloAck frame header".into());
    }
    let ack = HelloAck::decode(&ack_frame.payload)?;
    if ack.status != 0
        || ack.selected_minor > PROTOCOL_MINOR
        || ack.session_nonce == 0
        || ack.session_nonce != ack_frame.header.session_nonce
        || ack.process_id != client.server().process_id
        || ack.session_id != endpoint.session_id
    {
        return Err("HelloAck negotiation failed".into());
    }

    let mut samples = Vec::with_capacity(
        usize::try_from(options.count).map_err(|_| "sample count conversion failed")?,
    );
    for request_id in 1..=u64::from(options.count) {
        let health = Health {
            client_ticks: request_id,
        };
        let request = Frame::new(
            MessageKind::Health,
            health.encode().to_vec(),
            ack.session_nonce,
            request_id,
            0,
            0,
        )?;
        let started = Instant::now();
        client.write_frame(&request, options.io_timeout)?;
        let response = client.read_frame(options.io_timeout)?;
        let elapsed = started.elapsed();
        if response.header.kind != MessageKind::HealthAck
            || response.header.session_nonce != ack.session_nonce
            || response.header.request_id != request_id
            || Health::decode(&response.payload)? != health
        {
            return Err(format!("invalid HealthAck for request {request_id}").into());
        }
        samples.push(elapsed.as_micros());
    }

    let cancel_id = u64::from(options.count) + 1;
    let cancel = Frame::new(
        MessageKind::Cancel,
        Vec::new(),
        ack.session_nonce,
        cancel_id,
        0,
        0,
    )?;
    client.write_frame(&cancel, options.io_timeout)?;

    samples.sort_unstable();
    let p50 = percentile(&samples, 50);
    let p95 = percentile(&samples, 95);
    let p99 = percentile(&samples, 99);
    let maximum = samples.last().copied().unwrap_or_default();
    println!(
        "{{\"status\":\"passed\",\"count\":{},\"p50_us\":{},\"p95_us\":{},\"p99_us\":{},\"max_us\":{},\"session_id\":{},\"pipe\":\"{}\"}}",
        options.count,
        p50,
        p95,
        p99,
        maximum,
        endpoint.session_id,
        endpoint.pipe_name.replace('\\', "\\\\")
    );
    for (index, elapsed) in samples.into_iter().enumerate() {
        println!("sample\t{}\t{}", index + 1, elapsed);
    }
    Ok(())
}

fn percentile(samples: &[u128], percentile: usize) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    let index = (samples.len() - 1)
        .saturating_mul(percentile)
        .div_ceil(100)
        .min(samples.len() - 1);
    samples[index]
}

struct Options {
    count: u32,
    connect_timeout: Duration,
    io_timeout: Duration,
}

impl Options {
    fn parse(mut arguments: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut options = Self {
            count: 100,
            connect_timeout: Duration::from_millis(500),
            io_timeout: Duration::from_millis(500),
        };
        while let Some(argument) = arguments.next() {
            let value = arguments
                .next()
                .ok_or_else(|| format!("missing value for {argument}"))?;
            match argument.as_str() {
                "--count" => options.count = value.parse()?,
                "--connect-timeout-ms" => {
                    options.connect_timeout = Duration::from_millis(value.parse()?)
                }
                "--io-timeout-ms" => options.io_timeout = Duration::from_millis(value.parse()?),
                _ => return Err(format!("unknown argument: {argument}").into()),
            }
        }
        if options.count == 0 {
            return Err("--count must be positive".into());
        }
        Ok(options)
    }
}
