#![allow(unused)]
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{collections::HashMap, net::SocketAddr};
use thiserror::Error;

pub trait JsonCodec: Serialize + DeserializeOwned + Sized {
    fn serialize(&self) -> Result<Vec<u8>, CodecError> {
        let mut data = serde_json::to_vec(self).map_err(|_|CodecError::SerializationError)?;
        data.push(b'\n');
        Ok(data)
    }
    fn deserialize(bytes: &[u8]) -> Result<Self, CodecError> {
        serde_json::from_slice(bytes).map_err(|_| CodecError::DeserializationError)
    }
}

pub trait BinCodec: Serialize + DeserializeOwned {
    fn serialize_record(&self) -> Result<Vec<u8>, CodecError> {
         postcard::to_allocvec(self).map_err(|_| CodecError::SerializationError)
    }

    fn deserialize_record(bytes: &[u8]) -> Result<Self, CodecError> 
    where Self: Sized,
    {
        postcard::from_bytes(bytes).map_err(|_| CodecError::DeserializationError)
    }
}

#[derive(Debug, Error)]
pub enum CodecError {
    #[error("Failed to serialize record")]
    SerializationError, 

    #[error("Failed to serialize record")]
    DeserializationError,
}


impl<T: Serialize + DeserializeOwned> JsonCodec for T {}

pub type Server = SocketAddr;

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Request {
    Discover,
    Ping { server: Server, view: u32 },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Response {
    View(Option<View>),
    Ack,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub view_number: u32,
    pub primary: Server,
    pub backup: Option<Server>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Procedure {
    Response,
    Request,
}

//certain operations should be atomic e.g writes
#[derive(Serialize, Deserialize)]
pub enum DatabaseStub {
    Create(String),
    Put(String, String),
    Get(String),
    Append(String, String),
    Write(HashMap<String, String>), //atomic writes,
    MultiGet(Vec<String>),
    SingleDelete(String),
    NewIterator,
    Snapshot,
    CreateColumn(String), //serves as a namespace
}
