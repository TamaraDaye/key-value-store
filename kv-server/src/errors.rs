#![allow(unused)]
use std::io;
use thiserror::Error;
use protocol::CodecError;


#[derive(Debug, Error)]
pub enum WalError {
    #[error("Could not write record to WAL {0}")]
    WriteError(#[source] std::io::Error), 


    #[error("Failed to read record {0}")]
    ReadError(#[source]  io::Error), 

    #[error("Corrupted record")]
    CorruptRecord, 

    #[error("Failed serialize data")]
    SerializationError,

    #[error("Failed to deserialize data")]
    DeserializationError

}


#[derive(Debug, Error)]
pub enum SSTError {

    #[error("Failed to Write data to the Talbe {0}")]
    WriteError(#[source] std::io::Error),

    #[error("block size exceeds allowed")]
    BlockFault,

    #[error("Failed to read Table {0}")]
    ReadError(#[source] std::io::Error), 

    #[error("Failed to decode data")]
    DecodeError, 

    #[error("Corrupted table")]
    CorruptTable
}
