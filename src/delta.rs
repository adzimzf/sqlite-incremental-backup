use std::io::Read;

use byteorder::{LittleEndian, ReadBytesExt, WriteBytesExt};

use crate::error::{BackupError, Result};
use crate::utils;

pub const DELTA_MAGIC: &[u8; 8] = b"SQLIDELT";
pub const DELTA_VERSION: u32 = 1;
const HEADER_SIZE: usize = 8 + 4 + 8 + 4 + 4 + 4 + 32 + 1 + 8 + 8; // 85 bytes

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompressionAlg {
    None,
    Zstd(u8),
}

impl CompressionAlg {
    fn to_byte(self) -> u8 {
        match self {
            CompressionAlg::None => 0,
            CompressionAlg::Zstd(level) => level,
        }
    }

    fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(CompressionAlg::None),
            1..=21 => Some(CompressionAlg::Zstd(b)),
            _ => None,
        }
    }
}

/// Delta file header
#[derive(Debug, Clone)]
pub struct DeltaHeader {
    pub magic: [u8; 8],
    pub version: u32,
    pub parent_backup_id: u64,
    pub source_page_count: u32,
    pub page_size: u32,
    pub changed_page_count: u32,
    pub checksum: blake3::Hash,
    pub compression_alg: CompressionAlg,
    pub original_size_bytes: u64,
    pub compressed_size_bytes: u64,
}

/// A single changed page entry
#[derive(Debug, Clone)]
pub struct DeltaPageEntry {
    pub page_number: u32,
    pub data: Vec<u8>,
}

/// Serialize a list of changed pages into a compressed delta file
pub fn serialize_delta(
    pages: &[DeltaPageEntry],
    source_page_count: u32,
    page_size: u32,
    parent_id: u64,
    compression_level: u32,
) -> Result<Vec<u8>> {
    // Build uncompressed payload: [page_number(4) | data(page_size)] × N
    let mut payload = Vec::with_capacity(pages.len() * (4 + page_size as usize));
    for page in pages {
        payload.write_u32::<LittleEndian>(page.page_number)?;
        payload.extend_from_slice(&page.data);
    }

    let original_size = payload.len() as u64;
    let payload_checksum = utils::compute_blake3_bytes(&payload);

    // Compress
    let (compressed_data, compression_alg) = if compression_level > 0 {
        let compressed =
            zstd::encode_all(payload.as_slice(), compression_level as i32)
                .map_err(|e| BackupError::Compression(e.to_string()))?;
        (compressed, CompressionAlg::Zstd(compression_level as u8))
    } else {
        (payload.clone(), CompressionAlg::None)
    };

    let compressed_size = compressed_data.len() as u64;

    // Build header
    let mut buf = Vec::with_capacity(HEADER_SIZE + compressed_data.len());
    buf.extend_from_slice(DELTA_MAGIC);
    buf.write_u32::<LittleEndian>(DELTA_VERSION)?;
    buf.write_u64::<LittleEndian>(parent_id)?;
    buf.write_u32::<LittleEndian>(source_page_count)?;
    buf.write_u32::<LittleEndian>(page_size)?;
    buf.write_u32::<LittleEndian>(pages.len() as u32)?;
    buf.extend_from_slice(payload_checksum.as_bytes());
    buf.push(compression_alg.to_byte());
    buf.write_u64::<LittleEndian>(original_size)?;
    buf.write_u64::<LittleEndian>(compressed_size)?;

    // Append compressed payload
    buf.extend_from_slice(&compressed_data);

    Ok(buf)
}

/// Parse a delta file back into header and pages
pub fn parse_delta(data: &[u8], file_name: &str) -> Result<(DeltaHeader, Vec<DeltaPageEntry>)> {
    if data.len() < HEADER_SIZE {
        return Err(BackupError::CorruptDelta {
            file: file_name.to_string(),
            reason: "file too small for header".into(),
        });
    }

    let mut cursor = std::io::Cursor::new(data);

    // Read header
    let mut magic = [0u8; 8];
    cursor.read_exact(&mut magic)?;
    if &magic != DELTA_MAGIC {
        return Err(BackupError::CorruptDelta {
            file: file_name.to_string(),
            reason: format!("invalid magic: {:?}", magic),
        });
    }

    let version = cursor.read_u32::<LittleEndian>()?;
    if version != DELTA_VERSION {
        return Err(BackupError::CorruptDelta {
            file: file_name.to_string(),
            reason: format!("unsupported version: {}", version),
        });
    }

    let parent_backup_id = cursor.read_u64::<LittleEndian>()?;
    let source_page_count = cursor.read_u32::<LittleEndian>()?;
    let page_size = cursor.read_u32::<LittleEndian>()?;
    let changed_page_count = cursor.read_u32::<LittleEndian>()?;

    let mut checksum_bytes = [0u8; 32];
    cursor.read_exact(&mut checksum_bytes)?;
    let checksum = blake3::Hash::from(checksum_bytes);

    let alg_byte = {
        let mut b = [0u8; 1];
        cursor.read_exact(&mut b)?;
        b[0]
    };
    let compression_alg = CompressionAlg::from_byte(alg_byte).ok_or_else(|| BackupError::CorruptDelta {
        file: file_name.to_string(),
        reason: format!("invalid compression algorithm byte: {}", alg_byte),
    })?;

    let original_size_bytes = cursor.read_u64::<LittleEndian>()?;
    let compressed_size_bytes = cursor.read_u64::<LittleEndian>()?;

    let header = DeltaHeader {
        magic,
        version,
        parent_backup_id,
        source_page_count,
        page_size,
        changed_page_count,
        checksum,
        compression_alg,
        original_size_bytes,
        compressed_size_bytes,
    };

    // Read and decompress payload
    let remaining = &data[HEADER_SIZE..];
    if remaining.len() != compressed_size_bytes as usize {
        return Err(BackupError::CorruptDelta {
            file: file_name.to_string(),
            reason: format!(
                "compressed size mismatch: expected {} bytes, got {}",
                compressed_size_bytes,
                remaining.len()
            ),
        });
    }

    let payload = match header.compression_alg {
        CompressionAlg::None => remaining.to_vec(),
        CompressionAlg::Zstd(_) => zstd::decode_all(remaining)
            .map_err(|e| BackupError::CorruptDelta {
                file: file_name.to_string(),
                reason: format!("decompression failed: {}", e),
            })?,
    };

    // Verify checksum
    let actual_checksum = utils::compute_blake3_bytes(&payload);
    if actual_checksum != header.checksum {
        return Err(BackupError::CorruptDelta {
            file: file_name.to_string(),
            reason: format!(
                "checksum mismatch: expected {}, got {}",
                header.checksum, actual_checksum
            ),
        });
    }

    if payload.len() != original_size_bytes as usize {
        return Err(BackupError::CorruptDelta {
            file: file_name.to_string(),
            reason: format!(
                "original size mismatch: expected {} bytes, got {}",
                original_size_bytes,
                payload.len()
            ),
        });
    }

    // Parse page entries
    let mut pages = Vec::with_capacity(changed_page_count as usize);
    let mut cursor = std::io::Cursor::new(&payload);
    for _ in 0..changed_page_count {
        let page_number = cursor.read_u32::<LittleEndian>()?;
        let mut data = vec![0u8; page_size as usize];
        cursor.read_exact(&mut data)?;
        pages.push(DeltaPageEntry { page_number, data });
    }

    Ok((header, pages))
}
