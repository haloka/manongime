use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

pub const TOKEN_MAGIC: &[u8; 8] = b"CNIMETK1";
pub const ORDER_MAGIC: &[u8; 8] = b"CNIMEOG1";
pub const VERSION: u32 = 1;

pub fn write_u32(writer: &mut impl Write, value: u32) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

pub fn write_u64(writer: &mut impl Write, value: u64) -> io::Result<()> {
    writer.write_all(&value.to_le_bytes())
}

pub fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0_u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

pub fn read_u64(reader: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0_u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

pub struct SentenceReader {
    reader: BufReader<File>,
    done: bool,
}

impl SentenceReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut magic = [0_u8; 8];
        reader.read_exact(&mut magic)?;
        if &magic != TOKEN_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid encoded token magic: {}", path.display()),
            ));
        }
        let version = read_u32(&mut reader)?;
        if version != VERSION {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unsupported encoded token version {version}"),
            ));
        }
        Ok(Self {
            reader,
            done: false,
        })
    }

    pub fn next_sentence(&mut self) -> io::Result<Option<Vec<u32>>> {
        if self.done {
            return Ok(None);
        }
        let mut length_bytes = [0_u8; 4];
        match self.reader.read_exact(&mut length_bytes) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                self.done = true;
                return Ok(None);
            }
            Err(error) => return Err(error),
        }
        let length = u32::from_le_bytes(length_bytes) as usize;
        if length > 1_000_000 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("encoded sentence length {length} exceeds limit"),
            ));
        }
        let mut sentence = Vec::with_capacity(length);
        for _ in 0..length {
            sentence.push(read_u32(&mut self.reader)?);
        }
        Ok(Some(sentence))
    }
}
