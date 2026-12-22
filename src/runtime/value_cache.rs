use serde::{Deserialize, Serialize};

use super::{ErrBox, OkBox, Value};
use crate::compiled::FunctionId;

const VALUE_CACHE_MAGIC: &[u8] = b"SPARVAL5\0";
const MAX_CACHE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
enum Portable {
    Void,
    Int(i64),
    Float(f64),
    Bool(bool),
    String(String),
    Bytes(Vec<u8>),
    Args(Vec<String>),
    List(Vec<Portable>),
    Object(Vec<(String, Portable)>),
    Nominal(
        crate::evaluator::NominalId,
        crate::evaluator::NominalKind,
        Vec<crate::ast::SparType>,
        Vec<String>,
        u32,
        Box<Portable>,
    ),
    Map(Vec<(Portable, Portable)>),
    Option(Option<Box<Portable>>),
    Ok(Box<Portable>, bool, bool),
    Err(Box<Portable>, i32),
    Function(FunctionId),
    UInt(u64),
    Fixed(crate::numeric::FixedValue),
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: u32,
    compiler: String,
    value: Portable,
}

impl Portable {
    fn pack(value: &Value, depth: usize) -> Result<Self, String> {
        if depth > 64 {
            return Err("configuration cache nesting limit exceeded".into());
        }
        let next = depth + 1;
        Ok(match value {
            Value::Void => Self::Void,
            Value::Int(x) => Self::Int(*x),
            Value::UInt(x) => Self::UInt(*x),
            Value::Fixed(x) => Self::Fixed(*x),
            Value::Float(x) => Self::Float(*x),
            Value::Bool(x) => Self::Bool(*x),
            Value::String(x) => Self::String(x.clone()),
            Value::Bytes(x) => Self::Bytes(x.clone()),
            Value::Args(x) => Self::Args(x.clone()),
            Value::List(xs) => Self::List(
                xs.iter()
                    .map(|x| Self::pack(x, next))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(xs) => Self::Object(
                xs.iter()
                    .map(|(k, v)| Ok((k.to_string(), Self::pack(v, next)?)))
                    .collect::<Result<_, String>>()?,
            ),
            Value::Nominal(value) => {
                if value.initializing {
                    return Err("partially initialized struct cannot be cached".into());
                }
                Self::Nominal(
                    value.identity.clone(),
                    value.kind.clone(),
                    value.type_arguments.clone(),
                    value.private_fields.clone(),
                    value.private_owner_file,
                    Box::new(Self::pack(&value.value, next)?),
                )
            }
            Value::Map(xs) => Self::Map(
                xs.iter()
                    .map(|(k, v)| Ok((Self::pack(&k, next)?, Self::pack(v, next)?)))
                    .collect::<Result<_, String>>()?,
            ),
            Value::Option(x) => Self::Option(
                x.as_ref()
                    .map(|x| Self::pack(x, next).map(Box::new))
                    .transpose()?,
            ),
            Value::Result(Ok(x)) => {
                Self::Ok(Box::new(Self::pack(&x.value, next)?), x.quiet, x.pretty)
            }
            Value::Result(Err(x)) => Self::Err(Box::new(Self::pack(&x.value, next)?), x.exit_code),
            Value::Function(x) => Self::Function(*x),
            other => return Err(format!("{} cannot be cached", other.type_name())),
        })
    }

    fn unpack(self, depth: usize) -> Result<Value, String> {
        if depth > 64 {
            return Err("configuration cache nesting limit exceeded".into());
        }
        let next = depth + 1;
        Ok(match self {
            Self::Void => Value::Void,
            Self::Int(x) => Value::Int(x),
            Self::UInt(x) => Value::UInt(x),
            Self::Fixed(x) => Value::Fixed(x),
            Self::Float(x) => Value::Float(x),
            Self::Bool(x) => Value::Bool(x),
            Self::String(x) => Value::String(x),
            Self::Bytes(x) => Value::Bytes(x),
            Self::Args(x) => Value::Args(x),
            Self::List(xs) => Value::List(
                xs.into_iter()
                    .map(|x| x.unpack(next))
                    .collect::<Result<Vec<_>, _>>()?
                    .into(),
            ),
            Self::Object(xs) => Value::Object(
                xs.into_iter()
                    .map(|(k, v)| Ok((k, v.unpack(next)?)))
                    .collect::<Result<indexmap::IndexMap<_, _>, String>>()?
                    .into(),
            ),
            Self::Nominal(
                identity,
                kind,
                type_arguments,
                private_fields,
                private_owner_file,
                value,
            ) => Value::Nominal(super::Shared::from(super::value::NominalValue {
                identity,
                kind,
                type_arguments,
                private_fields,
                private_owner_file,
                initializing: false,
                value: value.unpack(next)?,
            })),
            Self::Map(xs) => Value::Map(
                xs.into_iter()
                    .map(|(k, v)| Ok((k.unpack(next)?, v.unpack(next)?)))
                    .collect::<Result<Vec<_>, String>>()?
                    .into(),
            ),
            Self::Option(x) => Value::Option(x.map(|x| x.unpack(next).map(Box::new)).transpose()?),
            Self::Ok(x, q, p) => Value::Result(Ok(OkBox::with_flags(x.unpack(next)?, q, p))),
            Self::Err(x, c) => Value::Result(Err(ErrBox::with_exit_code(x.unpack(next)?, c))),
            Self::Function(x) => Value::Function(x),
        })
    }
}

impl Value {
    /// Live resources, closures and processes make a value cache-ineligible.
    pub fn to_cache_bytes(&self) -> Result<Vec<u8>, String> {
        let envelope = Envelope {
            format: 5,
            compiler: env!("CARGO_PKG_VERSION").into(),
            value: Portable::pack(self, 0)?,
        };
        let payload = bitcode::serialize(&envelope).map_err(|e| e.to_string())?;
        if payload.len() > MAX_CACHE_BYTES {
            return Err("configuration cache exceeds size limit".into());
        }
        let mut bytes = Vec::with_capacity(VALUE_CACHE_MAGIC.len() + payload.len());
        bytes.extend_from_slice(VALUE_CACHE_MAGIC);
        bytes.extend_from_slice(&payload);
        Ok(bytes)
    }

    /// The caller must pair this with the exact compiled program that supplied its function IDs.
    pub fn from_cache_bytes(bytes: &[u8]) -> Result<Self, String> {
        let payload = bytes
            .strip_prefix(VALUE_CACHE_MAGIC)
            .ok_or_else(|| "configuration cache format changed".to_string())?;
        if payload.len() > MAX_CACHE_BYTES {
            return Err("configuration cache exceeds size limit".into());
        }
        let envelope: Envelope = bitcode::deserialize(payload).map_err(|e| e.to_string())?;
        if envelope.format != 5 || envelope.compiler != env!("CARGO_PKG_VERSION") {
            return Err("configuration cache version changed".into());
        }
        envelope.value.unpack(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn function_ref_roundtrip() {
        let source = Value::Object(
            indexmap::IndexMap::from([("callback".into(), Value::Function(FunctionId(7)))]).into(),
        );
        assert_eq!(
            Value::from_cache_bytes(&source.to_cache_bytes().unwrap()).unwrap(),
            source
        );
        assert!(Value::from_cache_bytes(b"broken").is_err());
        assert!(Value::from_cache_bytes(br#"{"format":1}"#).is_err());
        let mut old_header = source.to_cache_bytes().unwrap();
        old_header[..VALUE_CACHE_MAGIC.len()].copy_from_slice(b"SPARVAL3\0");
        assert!(Value::from_cache_bytes(&old_header).is_err());
        let oversized = vec![0; VALUE_CACHE_MAGIC.len() + MAX_CACHE_BYTES + 1];
        assert!(Value::from_cache_bytes(&oversized).is_err());
    }

    #[test]
    fn nominal_value_roundtrip_keeps_declaring_type() {
        let source = Value::Nominal(crate::runtime::Shared::from(
            crate::runtime::value::NominalValue {
                identity: crate::evaluator::NominalId {
                    module: "<source>".into(),
                    name: "Event".into(),
                },
                kind: crate::evaluator::NominalKind::Enum("Ready".into()),
                type_arguments: Vec::new(),
                private_fields: Vec::new(),
                private_owner_file: 0,
                initializing: false,
                value: Value::String("Ready".into()),
            },
        ));
        assert_eq!(
            Value::from_cache_bytes(&source.to_cache_bytes().unwrap()).unwrap(),
            source
        );
    }

    #[test]
    fn cached_nominal_retains_private_field_boundary() {
        let source = Value::Nominal(crate::runtime::Shared::from(
            crate::runtime::value::NominalValue {
                identity: crate::evaluator::NominalId {
                    module: "account.spar".into(),
                    name: "Account".into(),
                },
                kind: crate::evaluator::NominalKind::Struct,
                type_arguments: Vec::new(),
                private_fields: vec!["balance".into()],
                private_owner_file: 7,
                initializing: false,
                value: Value::Object(
                    indexmap::IndexMap::from([("balance".into(), Value::Int(7))]).into(),
                ),
            },
        ));
        let restored = Value::from_cache_bytes(&source.to_cache_bytes().unwrap()).unwrap();
        assert_eq!(restored, source);
        assert!(!format!("{restored:?}").contains("balance: Int(7)"));
        assert!(crate::structured_codec::runtime_value_to_json(&restored).is_err());
    }
}
