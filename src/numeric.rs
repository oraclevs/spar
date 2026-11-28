use serde::{Deserialize, Serialize};

use crate::ast::BinOp;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FixedKind {
    I8,
    I16,
    I32,
    U8,
    U16,
    U32,
    F32,
}

impl FixedKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::I8 => "i8",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::U8 => "u8",
            Self::U16 => "u16",
            Self::U32 => "u32",
            Self::F32 => "f32",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "i8" => Self::I8,
            "i16" => Self::I16,
            "i32" => Self::I32,
            "u8" => Self::U8,
            "u16" => Self::U16,
            "u32" => Self::U32,
            "f32" => Self::F32,
            _ => return None,
        })
    }

    pub fn is_integer(self) -> bool {
        self != Self::F32
    }

    pub fn permits_negation(self) -> bool {
        matches!(self, Self::I8 | Self::I16 | Self::I32 | Self::F32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum FixedValue {
    I8(i8),
    I16(i16),
    I32(i32),
    U8(u8),
    U16(u16),
    U32(u32),
    F32(f32),
}

pub enum FixedOutcome {
    Number(FixedValue),
    Bool(bool),
}

impl FixedValue {
    pub fn kind(self) -> FixedKind {
        match self {
            Self::I8(_) => FixedKind::I8,
            Self::I16(_) => FixedKind::I16,
            Self::I32(_) => FixedKind::I32,
            Self::U8(_) => FixedKind::U8,
            Self::U16(_) => FixedKind::U16,
            Self::U32(_) => FixedKind::U32,
            Self::F32(_) => FixedKind::F32,
        }
    }

    pub fn from_integer(kind: FixedKind, value: i128) -> Option<Self> {
        Some(match kind {
            FixedKind::I8 => Self::I8(value.try_into().ok()?),
            FixedKind::I16 => Self::I16(value.try_into().ok()?),
            FixedKind::I32 => Self::I32(value.try_into().ok()?),
            FixedKind::U8 => Self::U8(value.try_into().ok()?),
            FixedKind::U16 => Self::U16(value.try_into().ok()?),
            FixedKind::U32 => Self::U32(value.try_into().ok()?),
            FixedKind::F32 => return None,
        })
    }

    pub fn from_float(value: f64) -> Self {
        Self::F32(value as f32)
    }

    pub fn integer(self) -> Option<i128> {
        Some(match self {
            Self::I8(value) => value.into(),
            Self::I16(value) => value.into(),
            Self::I32(value) => value.into(),
            Self::U8(value) => value.into(),
            Self::U16(value) => value.into(),
            Self::U32(value) => value.into(),
            Self::F32(_) => return None,
        })
    }

    pub fn display(self) -> String {
        match self {
            Self::F32(value) => value.to_string(),
            other => other.integer().expect("integer variant").to_string(),
        }
    }

    pub fn bits(self) -> u64 {
        match self {
            Self::F32(value) => u64::from(value.to_bits()),
            other => other.integer().expect("integer variant") as i64 as u64,
        }
    }

    pub fn from_bits(kind: FixedKind, bits: u64) -> Self {
        match kind {
            FixedKind::I8 => Self::I8(bits as i8),
            FixedKind::I16 => Self::I16(bits as i16),
            FixedKind::I32 => Self::I32(bits as i32),
            FixedKind::U8 => Self::U8(bits as u8),
            FixedKind::U16 => Self::U16(bits as u16),
            FixedKind::U32 => Self::U32(bits as u32),
            FixedKind::F32 => Self::F32(f32::from_bits(bits as u32)),
        }
    }

    pub fn checked_binary(self, operation: BinOp, right: Self) -> Option<FixedOutcome> {
        if self.kind() != right.kind() {
            return None;
        }
        if let (Self::F32(left), Self::F32(right)) = (self, right) {
            return Some(match operation {
                BinOp::Add => FixedOutcome::Number(Self::F32(left + right)),
                BinOp::Sub => FixedOutcome::Number(Self::F32(left - right)),
                BinOp::Mul => FixedOutcome::Number(Self::F32(left * right)),
                BinOp::Div if right != 0.0 => FixedOutcome::Number(Self::F32(left / right)),
                BinOp::Rem if right != 0.0 => FixedOutcome::Number(Self::F32(left % right)),
                BinOp::Eq => FixedOutcome::Bool(left == right),
                BinOp::NotEq => FixedOutcome::Bool(left != right),
                BinOp::Lt => FixedOutcome::Bool(left < right),
                BinOp::Gt => FixedOutcome::Bool(left > right),
                BinOp::LtEq => FixedOutcome::Bool(left <= right),
                BinOp::GtEq => FixedOutcome::Bool(left >= right),
                _ => return None,
            });
        }
        let (left, right) = (self.integer()?, right.integer()?);
        let number = match operation {
            BinOp::Add => left.checked_add(right),
            BinOp::Sub => left.checked_sub(right),
            BinOp::Mul => left.checked_mul(right),
            BinOp::Div => left.checked_div(right),
            BinOp::Rem => left.checked_rem(right),
            BinOp::Eq => return Some(FixedOutcome::Bool(left == right)),
            BinOp::NotEq => return Some(FixedOutcome::Bool(left != right)),
            BinOp::Lt => return Some(FixedOutcome::Bool(left < right)),
            BinOp::Gt => return Some(FixedOutcome::Bool(left > right)),
            BinOp::LtEq => return Some(FixedOutcome::Bool(left <= right)),
            BinOp::GtEq => return Some(FixedOutcome::Bool(left >= right)),
            _ => return None,
        }?;
        Some(FixedOutcome::Number(Self::from_integer(
            self.kind(),
            number,
        )?))
    }

    pub fn checked_neg(self) -> Option<Self> {
        match self {
            Self::F32(value) => Some(Self::F32(-value)),
            other => Self::from_integer(other.kind(), other.integer()?.checked_neg()?),
        }
    }
}
