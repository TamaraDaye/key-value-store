#![allow(unused)]
use crate::errors::SSTError::{self, WriteError};
use crate::storage_engine::{OpType, TableEntry, Writer};
use std::fs::File;
use std::io::{self, ErrorKind, IoSlice, Read, Seek, Write};
use std::os::unix::prelude::FileExt;

//Entry header is the size of the header for each database entry
//block size is the size of a database block in a single page
//Footer size should represent the size of the block footer on full
pub const ENTRY_HEADER_SIZE: usize = 13;
pub const DEFAULT_BLOCK_SIZE: usize = 32 * 1024;
pub const FOOTER_SIZE: usize = 24;
pub const TABLE_MAGIC_NUMBER: u64 = 0x5253_4944_4955_4D31;
pub const BLOCK_INDEX_SIZE: usize = 20;

//Meta data for a single sst file
#[derive(Default, Debug)]
pub struct TableMetaData {
    pub data_size: u64,
    pub index_size: u64,
    pub raw_key_size: u64,
    pub number_of_entries: u64,
    pub data_blocks: u64,
}

//Index for data in a single block
#[derive(Debug)]
pub struct BlockIndex {
    pub block_offset: u32,
    pub block_size: u32,
    pub max_key_len: u32,
    pub max_seq: u64,
    pub max_key_start: u32,
}

pub struct SparseIndex {
    pub buffer: Vec<u8>,
    pub entries: Vec<BlockIndex>,
}

//Index data for table
#[derive(Debug)]
pub struct TableFooter {
    pub index_block_offset: u64,
    pub index_block_len: u64,
    pub index_metadata_len: u64,
    pub magic_number: u64,
}

impl TableFooter {
    pub fn encode(&self) -> [u8; FOOTER_SIZE] {
        let mut bytes = [0u8; FOOTER_SIZE];

        bytes[0..8].copy_from_slice(&self.index_block_offset.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.index_block_len.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.index_block_len.to_le_bytes());
        bytes[24..32].copy_from_slice(&self.magic_number.to_le_bytes());

        bytes
    }

    pub fn decode(footer: &[u8]) -> Result<Self, SSTError> {
        let index_block_offset = read_u64(&footer[0..8])?;
        let index_block_len = read_u64(&footer[8..16])?;
        let index_metadata_len = read_u64(&footer[16..24])?;
        let magic_number = read_u64(&footer[24..32])?;

        Ok(Self {
            index_block_offset,
            index_block_len,
            index_metadata_len,
            magic_number,
        })
    }
}

pub struct BlockOffsetDirectory {
    pub num_entries: u32,
    entries: Vec<u8>,
}

impl BlockOffsetDirectory {
    pub fn new() -> Self {
        Self {
            entries: vec![],
            num_entries: 0,
        }
    }

    pub fn clear(&mut self) {
        self.num_entries = 0;
        self.entries.clear();
    }

    pub fn push(&mut self, offset: u32) {
        self.num_entries += 1;

        self.entries.extend_from_slice(&offset.to_le_bytes());
    }

    pub fn finish(&mut self) {
        self.entries
            .extend_from_slice(&self.num_entries.to_le_bytes());
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

fn encode_entry_header(
    dst: &mut [u8; ENTRY_HEADER_SIZE],
    key_len: usize,
    seq_num: u64,
    op_type: OpType,
) -> io::Result<()> {
    let key_len = u32::try_from(key_len)
        .map_err(|_| io::Error::new(ErrorKind::InvalidInput, "key length exceeds u32"))?;
    dst[0] = op_type as u8;
    dst[1..4].copy_from_slice(&key_len.to_le_bytes());
    dst[4..].copy_from_slice(&seq_num.to_le_bytes());
    Ok(())
}

fn read_u32(bytes: &[u8]) -> Result<u32, SSTError> {
    Ok(u32::from_le_bytes(
        bytes.try_into().map_err(|_| SSTError::DecodeError)?,
    ))
}

fn read_u64(bytes: &[u8]) -> Result<u64, SSTError> {
    Ok(u64::from_le_bytes(
        bytes.try_into().map_err(|_| SSTError::DecodeError)?,
    ))
}

pub struct SSTableBuilder<W: Writer> {
    writer: W,
    block_buf: Vec<u8>,
    block_directory: BlockOffsetDirectory,
    block_offset: u32,
    sparse_index: SparseIndex,
    last_key: Vec<u8>,
    last_seq: u64,
    max_block_bytes: usize,
    table_size: usize,
}

impl<W: Writer> SSTableBuilder<W> {
    fn new(w: W, block_size: usize) -> Self {
        Self {
            writer: w,
            block_buf: Vec::with_capacity(DEFAULT_BLOCK_SIZE),
            block_directory: BlockOffsetDirectory::new(),
            block_offset: 0,
            sparse_index: SparseIndex {
                entries: vec![],
                buffer: vec![],
            },
            last_key: vec![],
            last_seq: 0,
            max_block_bytes: block_size,
            table_size: 0,
        }
    }

    pub fn add(&mut self, entry: TableEntry) -> Result<(), SSTError> {
        let mut header = [0u8; ENTRY_HEADER_SIZE];

        encode_entry_header(
            &mut header,
            entry.key_bytes.len(),
            entry.seq_num,
            entry.op_type,
        );

        let entry_size: usize = entry.key_bytes.len() + entry.value_bytes.len();
        self.check_block_capacity(entry_size).unwrap();
        self.block_directory.push(self.block_buf.len() as u32);
        self.block_buf.extend_from_slice(&header);
        self.block_buf.extend_from_slice(entry.key_bytes);
        self.block_buf.extend_from_slice(entry.value_bytes);
        self.last_key.clear();
        self.last_key.extend_from_slice(entry.key_bytes);
        self.last_seq = entry.seq_num;

        Ok(())
    }

    fn check_block_capacity(&mut self, entry_size: usize) -> Result<(), SSTError> {
        if (self.block_buf.len()
            + ENTRY_HEADER_SIZE
            + entry_size
            + (self.block_directory.num_entries as usize + 1) * 4
            + 4)
            > self.max_block_bytes as usize
        {
            if self.block_directory.num_entries > 0 {
                self.flush_block()?;
            }
        }

        Ok(())
    }

    fn flush_block(&mut self) -> Result<(), SSTError> {
        self.block_directory.finish();
        self.block_buf
            .extend_from_slice(self.block_directory.as_slice());

        self.writer
            .write_all(&self.block_buf)
            .map_err(SSTError::WriteError)?;

        let block_size = u32::try_from(self.block_buf.len()).map_err(|_| SSTError::BlockFault)?;

        let max_key_start = self.sparse_index.buffer.len() as u32;

        self.sparse_index.buffer.extend_from_slice(&self.last_key);

        self.sparse_index.entries.push(BlockIndex {
            block_offset: self.block_offset,
            block_size,
            max_seq: self.last_seq,
            max_key_len: self.last_key.len() as u32,
            max_key_start,
        });

        self.block_offset += block_size;
        self.table_size += self.block_buf.len();
        self.block_buf.clear();
        self.block_directory.clear();
        Ok(())
    }

    pub fn finish(mut self) -> Result<(), SSTError> {
        if self.block_directory.num_entries > 0 {
            self.flush_block()?;
        }

        let index_block_offset = self.block_offset as u64;

        for index in &self.sparse_index.entries {
            let key_len = u32::try_from(index.max_key_len).map_err(|_| {
                io::Error::new(ErrorKind::InvalidInput, "index key length exceeds u32")
            })?;

            self.block_buf
                .extend_from_slice(&index.block_offset.to_le_bytes());
            self.block_buf
                .extend_from_slice(&index.block_size.to_le_bytes());
            self.block_buf.extend_from_slice(&key_len.to_le_bytes());
            self.block_buf
                .extend_from_slice(&index.max_seq.to_le_bytes());
        }

        self.block_buf.extend_from_slice(&self.sparse_index.buffer);

        let index_block_len = self.block_buf.len() as u64;
        self.writer
            .write_all(&self.block_buf)
            .map_err(SSTError::WriteError)?;

        let table_footer = TableFooter {
            index_block_offset,
            index_block_len,
            index_metadata_len: (self.sparse_index.entries.len()
                * std::mem::size_of::<BlockIndex>()) as u64,
            magic_number: TABLE_MAGIC_NUMBER,
        }
        .encode();

        self.writer
            .write_all(&table_footer)
            .map_err(SSTError::WriteError)?;
        self.table_size += FOOTER_SIZE;

        self.writer.flush().map_err(SSTError::WriteError)?;
        self.writer.sync_data();
        Ok(())
    }
}

pub trait Reader: Read + Seek {
    fn pread_exact(&mut self, buffer: &mut [u8], offset: u64) -> Result<(), SSTError>;

    fn size(&self) -> Result<u64, SSTError>;

    // fn pread_at(&mut self, buffer: &mut [u8], offset: u64) -> Result<(), SSTError>;
}

impl Reader for File {
    fn pread_exact(&mut self, buffer: &mut [u8], offset: u64) -> Result<(), SSTError> {
        self.read_exact_at(buffer, offset)
            .map_err(SSTError::ReadError)?;
        Ok(())
    }

    fn size(&self) -> Result<u64, SSTError> {
        let table_size = self.metadata().map_err(SSTError::ReadError)?.len();

        Ok(table_size)
    }

    // fn pread_at(&mut self, buffer: &mut [u8], offset: u64) -> Result<(), SSTError> {
    //     let mut n = 0;
    //     self.read_at(buffer, offset)?;
    //     Ok(())
    // }
}

pub struct SSTableReader<R: Reader> {
    reader: R,
    sparse_index: Vec<BlockIndex>,
    block: Vec<u8>,
}

impl<R: Reader> SSTableReader<R> {
    fn read_footer(&mut self) -> Result<TableFooter, SSTError> {
        let table_size = self.reader.size()?;
        let mut table_footer = [0; 32];
        self.reader
            .pread_exact(&mut table_footer, table_size - FOOTER_SIZE as u64)?;
        let table_footer = TableFooter::decode(&table_footer)?;

        if table_footer.magic_number != TABLE_MAGIC_NUMBER {
            return Err(SSTError::CorruptTable);
        }

        if table_footer.index_block_offset + table_footer.index_block_len
            != table_size - FOOTER_SIZE as u64
        {
            return Err(SSTError::CorruptTable);
        }

        Ok(table_footer)
    }

    fn read_sparse_index(&mut self, table_footer: TableFooter) -> Result<SparseIndex, SSTError> {
        let mut buffer = vec![0u8; table_footer.index_block_len as usize];

        self.reader
            .pread_exact(&mut buffer, table_footer.index_block_offset)?;

        let mut cursor = 0;

        let mut sparse_index: Vec<BlockIndex> = Vec::new();

        let keys = &buffer[table_footer.index_metadata_len as usize..];

        let mut key_cursor = table_footer.index_metadata_len as usize;

        while cursor < buffer[0..table_footer.index_metadata_len as usize].len() {
            let block_offset = read_u32(&buffer[cursor..cursor + 4])?;
            cursor += 4;
            let block_size = read_u32(&buffer[cursor..cursor + 4])?;
            cursor += 4;
            let max_key_len = read_u32(&buffer[cursor..cursor + 4])? as u32;
            cursor += 4;
            let max_seq = read_u64(&buffer[cursor..cursor + 8])?;
            cursor += 8;

            sparse_index.push({
                BlockIndex {
                    block_offset,
                    block_size,
                    max_key_len,
                    max_seq,
                    max_key_start: key_cursor as u32,
                }
            });

            key_cursor += max_key_len as usize;
        }

        let sparse_index = SparseIndex {
            entries: sparse_index,
            buffer: Vec::from(&buffer[table_footer.index_metadata_len as usize..]),
        };

        Ok(sparse_index)
    }


    fn read(&self, key: &[u8]) -> TableEntry<'_> {
        todo!()
    }
}
