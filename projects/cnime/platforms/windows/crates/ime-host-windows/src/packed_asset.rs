//! Runtime assets stored compressed (docs/127). A packed file is the magic `CNIMELZ1`, the unpacked
//! length (u64, little endian) and one LZMS stream of the Windows Compression API. Unpacking yields
//! the original bytes, so a packed JSON asset parses exactly as the plain file did; a file without
//! the magic is returned unchanged.
use std::error::Error;
use std::io::{self, Read};
use std::path::Path;

use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Storage::Compression::{
    COMPRESS_ALGORITHM_LZMS, COMPRESSOR_HANDLE, CloseCompressor, CloseDecompressor, Compress,
    CreateCompressor, CreateDecompressor, DECOMPRESSOR_HANDLE, Decompress,
};

const MAGIC: &[u8; 8] = b"CNIMELZ1";
const HEADER_LEN: usize = 16;
const PACK_ARGUMENT: &str = "--pack-asset";
const UNPACK_ARGUMENT: &str = "--unpack-asset";
const COMMAND_LIMIT: u64 = 1 << 30;

/// Reads an asset that may be packed. Both the file and its unpacked bytes are bounded by `limit`.
pub fn read(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::other("asset exceeds bound"));
    }
    if bytes.starts_with(MAGIC) {
        unpack(&bytes, limit)
    } else {
        Ok(bytes)
    }
}

/// Handles `--pack-asset IN OUT` and `--unpack-asset IN OUT`, which packaging and the release
/// gate use, so every reader shares this one implementation. Any other command line is not ours.
pub fn command(arguments: &[String]) -> Option<Result<(), Box<dyn Error>>> {
    let [flag, input, output] = arguments else {
        return None;
    };
    let (input, output) = (Path::new(input), Path::new(output));
    match flag.as_str() {
        PACK_ARGUMENT => Some(pack_file(input, output)),
        UNPACK_ARGUMENT => Some(
            read(input, COMMAND_LIMIT)
                .and_then(|bytes| std::fs::write(output, bytes))
                .map_err(Into::into),
        ),
        _ => None,
    }
}

fn pack_file(input: &Path, output: &Path) -> Result<(), Box<dyn Error>> {
    let plain = std::fs::read(input)?;
    if plain.starts_with(MAGIC) {
        return Err("asset is already packed".into());
    }
    let packed = pack(&plain)?;
    // The packed file must reproduce the input byte for byte before it may replace it.
    if unpack(&packed, COMMAND_LIMIT)? != plain {
        return Err("packed asset does not round-trip".into());
    }
    std::fs::write(output, &packed)?;
    println!(
        "{{\"schema\":\"cnime-packed-asset-v1\",\"bytes\":{},\"packed_bytes\":{}}}",
        plain.len(),
        packed.len()
    );
    Ok(())
}

fn pack(plain: &[u8]) -> io::Result<Vec<u8>> {
    if plain.is_empty() {
        return Err(io::Error::other("cannot pack an empty asset"));
    }
    let mut handle = COMPRESSOR_HANDLE::default();
    // SAFETY: the out pointer is a live handle slot; default allocation routines are used.
    unsafe { CreateCompressor(COMPRESS_ALGORITHM_LZMS, None, &mut handle) }?;
    let result = compress(handle, plain);
    // SAFETY: the handle came from CreateCompressor and is closed exactly once.
    let _ = unsafe { CloseCompressor(handle) };
    let stream = result?;
    let mut packed = Vec::with_capacity(HEADER_LEN + stream.len());
    packed.extend_from_slice(MAGIC);
    packed.extend_from_slice(&(plain.len() as u64).to_le_bytes());
    packed.extend_from_slice(&stream);
    Ok(packed)
}

fn compress(handle: COMPRESSOR_HANDLE, plain: &[u8]) -> io::Result<Vec<u8>> {
    let mut needed = 0_usize;
    // A call without an output buffer reports the size the stream needs.
    // SAFETY: the input pointer and length describe `plain`; no output buffer is passed.
    let query = unsafe {
        Compress(
            handle,
            Some(plain.as_ptr().cast()),
            plain.len(),
            None,
            0,
            &mut needed,
        )
    };
    match query {
        Err(error) if error.code() == ERROR_INSUFFICIENT_BUFFER.to_hresult() => {}
        Err(error) => return Err(error.into()),
        Ok(()) => return Err(io::Error::other("compressor reported no output size")),
    }
    let mut stream = vec![0_u8; needed];
    let mut written = 0_usize;
    // SAFETY: the pointers and lengths describe `plain` and the writable `stream`.
    unsafe {
        Compress(
            handle,
            Some(plain.as_ptr().cast()),
            plain.len(),
            Some(stream.as_mut_ptr().cast()),
            stream.len(),
            &mut written,
        )
    }?;
    stream.truncate(written);
    Ok(stream)
}

fn unpack(packed: &[u8], limit: u64) -> io::Result<Vec<u8>> {
    if packed.len() <= HEADER_LEN {
        return Err(io::Error::other("packed asset is truncated"));
    }
    let length = u64::from_le_bytes(packed[8..HEADER_LEN].try_into().unwrap());
    if length > limit {
        return Err(io::Error::other("asset exceeds bound"));
    }
    if length == 0 {
        return Err(io::Error::other("packed asset is empty"));
    }
    let mut plain = vec![0_u8; length as usize];
    let mut handle = DECOMPRESSOR_HANDLE::default();
    // SAFETY: the out pointer is a live handle slot; default allocation routines are used.
    unsafe { CreateDecompressor(COMPRESS_ALGORITHM_LZMS, None, &mut handle) }?;
    let stream = &packed[HEADER_LEN..];
    let mut written = 0_usize;
    // SAFETY: the pointers and lengths describe the stream and the writable `plain`.
    let result = unsafe {
        Decompress(
            handle,
            Some(stream.as_ptr().cast()),
            stream.len(),
            Some(plain.as_mut_ptr().cast()),
            plain.len(),
            Some(&mut written),
        )
    };
    // SAFETY: the handle came from CreateDecompressor and is closed exactly once.
    let _ = unsafe { CloseDecompressor(handle) };
    result?;
    if written != plain.len() {
        return Err(io::Error::other("packed asset length mismatch"));
    }
    Ok(plain)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_assets_round_trip_and_plain_files_pass_through() {
        let plain =
            br#"{"schema":"cnime-quantity-syntax-v1","rows":[1,2,3,1,2,3,1,2,3]}"#.repeat(200);
        let packed = pack(&plain).unwrap();
        assert!(packed.starts_with(MAGIC) && packed.len() < plain.len());
        assert_eq!(unpack(&packed, COMMAND_LIMIT).unwrap(), plain);
        assert!(unpack(&packed, plain.len() as u64 - 1).is_err());
        assert!(unpack(&packed[..packed.len() - 8], COMMAND_LIMIT).is_err());
        let mut longer = packed.clone();
        longer[8..HEADER_LEN].copy_from_slice(&(plain.len() as u64 + 1).to_le_bytes());
        assert!(unpack(&longer, COMMAND_LIMIT).is_err());

        let directory = std::env::temp_dir().join(format!("cnime-packed-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let (plain_path, packed_path) = (directory.join("a.json"), directory.join("a.lz"));
        std::fs::write(&plain_path, &plain).unwrap();
        std::fs::write(&packed_path, &packed).unwrap();
        assert_eq!(read(&plain_path, COMMAND_LIMIT).unwrap(), plain);
        assert_eq!(read(&packed_path, COMMAND_LIMIT).unwrap(), plain);
        assert!(read(&packed_path, plain.len() as u64 - 1).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
