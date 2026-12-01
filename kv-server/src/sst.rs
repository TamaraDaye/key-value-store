#![allow(unused)]
use crate::storage_engine::{OpType, TableEntry, Writer};
use std::fs::File;
use std::io::{self, ErrorKind, IoSlice, Read, Write};

//Entry header is the size of the header for each database entry
//block size is the size of a database block in a single page
//Footer size should represent the size of the block footer on full
pub const ENTRY_HEADER_SIZE: usize = 13;
pub const DEFAULT_BLOCK_SIZE: usize = 32 * 1024;
pub const FOOTER_SIZE: usize = 24;
pub const TABLE_MAGIC_NUMBER: u64 = 0x5253_4944_4955_4D31;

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
    pub max_seq: u64,
    pub max_key: Vec<u8>,
}

//Index data for table
#[derive(Debug)]
pub struct TableFooter {
    pub index_block_offset: u64,
    pub index_block_len: u64,
    pub magic_number: u64,
}

impl TableFooter {
    pub fn encode(&self) -> [u8; FOOTER_SIZE] {
        let mut bytes = [0u8; FOOTER_SIZE];

        bytes[0..8].copy_from_slice(&self.index_block_offset.to_le_bytes());
        bytes[8..16].copy_from_slice(&self.index_block_len.to_le_bytes());
        bytes[16..24].copy_from_slice(&self.magic_number.to_le_bytes());

        bytes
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

pub struct SSTableBuilder<W: Writer> {
    writer: W,
    block_buf: Vec<u8>,
    block_directory: BlockOffsetDirectory,
    block_offset: u32,
    sparse_index: Vec<BlockIndex>,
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
            sparse_index: vec![],
            last_key: vec![],
            last_seq: 0,
            max_block_bytes: block_size,
            table_size: 0,
        }
    }

    pub fn add(&mut self, entry: TableEntry) {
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
    }

    fn check_block_capacity(&mut self, entry_size: usize) -> io::Result<()> {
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

    fn flush_block(&mut self) -> io::Result<()> {
        self.block_directory.finish();
        self.block_buf
            .extend_from_slice(self.block_directory.as_slice());

        self.writer.write_all(&self.block_buf)?;
        let index = BlockIndex {
            block_offset: self.block_offset,
            block_size: self.block_buf.len() as u32,
            max_seq: self.last_seq,
            max_key: self.last_key.clone(),
        };

        self.sparse_index.push(index);
        self.block_offset += self.block_buf.len() as u32;
        self.table_size += self.block_buf.len();
        self.block_buf.clear();
        self.block_directory.clear();
        Ok(())
    }

    fn finish(&mut self) -> io::Result<()> {
        self.flush_block()?;
        let index_block_offset = self.block_offset as u64;

        for index in &self.sparse_index {
            self.block_buf
                .extend_from_slice(&index.block_offset.to_le_bytes());
            self.block_buf
                .extend_from_slice(&index.block_size.to_le_bytes());
            self.block_buf
                .extend_from_slice(&index.max_key.len().to_le_bytes());
            self.block_buf
                .extend_from_slice(&index.max_seq.to_le_bytes());
            self.block_buf.extend_from_slice(&index.max_key.as_slice());
        }

        let index_block_len = self.block_buf.len() as u64;

        self.flush_block()?;

        let table_footer = TableFooter {
            index_block_offset,
            index_block_len,
            magic_number: TABLE_MAGIC_NUMBER,
        }
        .encode();

        self.writer.write_all(&table_footer)?;

        Ok(())
    }
}

pub struct SSTableReader<R: Read> {
    reader: R,
    sparse_index: Vec<BlockIndex>,
}
