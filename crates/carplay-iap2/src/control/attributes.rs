//! Shared machinery for the update messages the device pushes (Now Playing, route guidance,
//! calls, power): every attribute is optional, iOS sends only what changed, and anything this
//! crate cannot read is kept rather than dropped.
//!
//! [`attributes!`] declares a struct of optional (or repeated) attributes, one parameter ID
//! each, and generates `from_params`, `to_params` and `merge`. Parsing never fails as a
//! whole: a parameter with an unknown ID, or with data of the wrong shape for its attribute,
//! is logged at debug level and kept in the struct's `other` list.
//!
//! [`wire_enum!`] declares a one-byte enum with an `Other(u8)` variant for values no source
//! names.

use super::{MessageError, Param};

/// A value carried by one parameter.
pub(crate) trait AttributeValue: Sized + Clone {
    /// Reads the value from a parameter.
    fn decode(param: &Param) -> Result<Self, MessageError>;
    /// Writes the value as parameter `id`.
    fn encode(&self, id: u16) -> Result<Param, MessageError>;
    /// Applies a newer value: replaces it, or merges attribute by attribute for groups.
    fn merge_from(&mut self, update: &Self) {
        self.clone_from(update);
    }
}

/// How an attribute field holds its parameter: `Option<T>` for a single parameter (the last
/// one wins), `Vec<T>` for a repeated one.
pub(crate) trait Slot {
    /// Stores a received parameter.
    fn absorb(&mut self, param: &Param) -> Result<(), MessageError>;
    /// Appends the field's parameters.
    fn emit(&self, id: u16, out: &mut Vec<Param>) -> Result<(), MessageError>;
    /// Applies a partial update: present values replace (or merge into) the current ones.
    fn merge_slot(&mut self, update: &Self);
    /// True when the field carries nothing.
    fn is_absent(&self) -> bool;
}

impl<T: AttributeValue> Slot for Option<T> {
    fn absorb(&mut self, param: &Param) -> Result<(), MessageError> {
        *self = Some(T::decode(param)?);
        Ok(())
    }

    fn emit(&self, id: u16, out: &mut Vec<Param>) -> Result<(), MessageError> {
        if let Some(value) = self {
            out.push(value.encode(id)?);
        }
        Ok(())
    }

    fn merge_slot(&mut self, update: &Self) {
        match (self.as_mut(), update) {
            (Some(current), Some(newer)) => current.merge_from(newer),
            (None, Some(newer)) => *self = Some(newer.clone()),
            (_, None) => {}
        }
    }

    fn is_absent(&self) -> bool {
        self.is_none()
    }
}

impl<T: AttributeValue> Slot for Vec<T> {
    fn absorb(&mut self, param: &Param) -> Result<(), MessageError> {
        self.push(T::decode(param)?);
        Ok(())
    }

    fn emit(&self, id: u16, out: &mut Vec<Param>) -> Result<(), MessageError> {
        for value in self {
            out.push(value.encode(id)?);
        }
        Ok(())
    }

    /// A repeated attribute arrives whole, so a non-empty update replaces the list.
    fn merge_slot(&mut self, update: &Self) {
        if !update.is_empty() {
            self.clone_from(update);
        }
    }

    fn is_absent(&self) -> bool {
        self.is_empty()
    }
}

/// Reads a big-endian unsigned integer of 1, 2, 4 or 8 bytes. The width of some attributes
/// varies, so any width is accepted as long as the value fits the field.
fn read_uint(param: &Param) -> Result<u64, MessageError> {
    match param.data.len() {
        1 | 2 | 4 | 8 => Ok(param
            .data
            .iter()
            .fold(0u64, |value, &byte| (value << 8) | u64::from(byte))),
        _ => Err(MessageError::BadParam {
            id: param.id,
            reason: "integer is not 1, 2, 4 or 8 bytes",
        }),
    }
}

macro_rules! unsigned_value {
    ($($ty:ty),*) => {$(
        impl AttributeValue for $ty {
            fn decode(param: &Param) -> Result<Self, MessageError> {
                <$ty>::try_from(read_uint(param)?).map_err(|_| MessageError::BadParam {
                    id: param.id,
                    reason: "integer out of range",
                })
            }

            fn encode(&self, id: u16) -> Result<Param, MessageError> {
                Ok(Param::blob(id, self.to_be_bytes().to_vec()))
            }
        }
    )*};
}

unsigned_value!(u8, u16, u32, u64);

impl AttributeValue for i16 {
    fn decode(param: &Param) -> Result<Self, MessageError> {
        param.as_i16()
    }

    fn encode(&self, id: u16) -> Result<Param, MessageError> {
        Ok(Param::i16(id, *self))
    }
}

/// A boolean: one byte, or an empty parameter meaning "true" (some attributes are flags).
impl AttributeValue for bool {
    fn decode(param: &Param) -> Result<Self, MessageError> {
        if param.data.is_empty() {
            Ok(true)
        } else {
            param.as_bool()
        }
    }

    fn encode(&self, id: u16) -> Result<Param, MessageError> {
        Ok(Param::bool(id, *self))
    }
}

impl AttributeValue for String {
    fn decode(param: &Param) -> Result<Self, MessageError> {
        param.as_utf8().map(str::to_owned)
    }

    fn encode(&self, id: u16) -> Result<Param, MessageError> {
        if self.contains('\0') {
            return Err(MessageError::BadParam {
                id,
                reason: "string contains NUL",
            });
        }
        Ok(Param::utf8(id, self))
    }
}

/// A list of 16-bit values in one parameter.
impl AttributeValue for Vec<u16> {
    fn decode(param: &Param) -> Result<Self, MessageError> {
        param.as_u16_list()
    }

    fn encode(&self, id: u16) -> Result<Param, MessageError> {
        Ok(Param::u16_list(id, self))
    }
}

/// Merges attribute `id` of an update: when the update carries the attribute, its value
/// replaces both the current value and any raw copy of the ID in `current_other`. An
/// attribute the update carries only raw (it did not parse) clears the current value; the
/// raw copy then arrives through [`merge_other`].
pub(crate) fn merge_field<S: Slot + Default>(
    current: &mut S,
    current_other: &mut Vec<Param>,
    update: &S,
    update_other: &[Param],
    id: u16,
) {
    if !update.is_absent() {
        current_other.retain(|param| param.id != id);
        current.merge_slot(update);
    } else if update_other.iter().any(|param| param.id == id) {
        *current = S::default();
    }
}

/// Replaces the parameters in `current` whose IDs appear in `update` with those of
/// `update`.
pub(crate) fn merge_other(current: &mut Vec<Param>, update: &[Param]) {
    if update.is_empty() {
        return;
    }
    current.retain(|param| !update.iter().any(|newer| newer.id == param.id));
    current.extend(update.iter().cloned());
}

/// Declares a struct of attributes. See the module docs.
///
/// ```ignore
/// attributes! {
///     /// Doc.
///     pub struct Example {
///         /// A single optional parameter.
///         ids::example::TITLE => title: Option<String>,
///         /// A repeated parameter.
///         ids::example::ANGLE => angles: Vec<i16>,
///     }
/// }
/// ```
macro_rules! attributes {
    (
        $(#[$meta:meta])*
        pub struct $name:ident {
            $(
                $(#[$field_meta:meta])*
                $id:path => $field:ident : $ty:ty,
            )*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Default, PartialEq, Eq)]
        #[cfg_attr(
            feature = "serde",
            derive(serde::Serialize),
            serde(rename_all = "camelCase")
        )]
        pub struct $name {
            $(
                $(#[$field_meta])*
                #[cfg_attr(
                    feature = "serde",
                    serde(skip_serializing_if = "crate::control::attributes::Slot::is_absent")
                )]
                pub $field: $ty,
            )*
            /// Parameters with IDs this type does not model, or whose data did not have the
            /// expected shape, in wire order.
            #[cfg_attr(feature = "serde", serde(skip_serializing_if = "Vec::is_empty"))]
            pub other: Vec<$crate::control::Param>,
        }

        impl $name {
            /// Reads the attributes from parameters. Never fails: unknown or malformed
            /// parameters go to `other`.
            pub fn from_params(params: &[$crate::control::Param]) -> Self {
                let mut out = Self::default();
                for param in params {
                    let result = match param.id {
                        $(
                            $id => $crate::control::attributes::Slot::absorb(
                                &mut out.$field,
                                param,
                            ),
                        )*
                        _ => {
                            out.other.push(param.clone());
                            continue;
                        }
                    };
                    if let Err(err) = result {
                        tracing::debug!(
                            id = param.id,
                            %err,
                            concat!("kept malformed ", stringify!($name), " attribute raw"),
                        );
                        out.other.push(param.clone());
                    }
                }
                out
            }

            /// The attributes as parameters, in ascending ID order (repeated parameters keep
            /// their order).
            pub fn to_params(
                &self,
            ) -> Result<Vec<$crate::control::Param>, $crate::control::MessageError> {
                let mut out = Vec::new();
                $(
                    $crate::control::attributes::Slot::emit(&self.$field, $id, &mut out)?;
                )*
                out.extend(self.other.iter().cloned());
                out.sort_by_key(|param| param.id);
                Ok(out)
            }

            /// Applies a partial update: every attribute present in `update` replaces the
            /// current value (groups merge attribute by attribute, repeated attributes are
            /// replaced as a whole), and absent ones are left alone. An attribute `update`
            /// kept raw in `other` counts as present: it replaces the current value, and a
            /// value replaces a raw copy, so no ID holds a stale value beside a newer one.
            pub fn merge(&mut self, update: &Self) {
                $(
                    $crate::control::attributes::merge_field(
                        &mut self.$field,
                        &mut self.other,
                        &update.$field,
                        &update.other,
                        $id,
                    );
                )*
                $crate::control::attributes::merge_other(&mut self.other, &update.other);
            }

            /// True when no attribute is present.
            pub fn is_empty(&self) -> bool {
                true $(&& $crate::control::attributes::Slot::is_absent(&self.$field))*
                    && self.other.is_empty()
            }
        }

        impl $crate::control::attributes::AttributeValue for $name {
            fn decode(
                param: &$crate::control::Param,
            ) -> Result<Self, $crate::control::MessageError> {
                Ok(Self::from_params(&param.as_group()?))
            }

            fn encode(
                &self,
                id: u16,
            ) -> Result<$crate::control::Param, $crate::control::MessageError> {
                $crate::control::Param::group(id, &self.to_params()?)
            }

            fn merge_from(&mut self, update: &Self) {
                self.merge(update);
            }
        }
    };
}

/// Adds `to_message`/`from_message` to an [`attributes!`] struct that is a whole message.
macro_rules! attribute_message {
    ($name:ident, $id:path, $label:literal) => {
        impl $name {
            #[doc = concat!("Builds the ", $label, " message.")]
            pub fn to_message(
                &self,
            ) -> Result<$crate::control::Message, $crate::control::MessageError> {
                Ok($crate::control::Message::new($id, self.to_params()?))
            }

            #[doc = concat!("Parses a ", $label, " message.")]
            ///
            /// Only a different message ID is an error.
            pub fn from_message(
                message: &$crate::control::Message,
            ) -> Result<Self, $crate::control::MessageError> {
                message.expect_id($id)?;
                Ok(Self::from_params(&message.params))
            }
        }
    };
}

/// Declares a one-byte enum with an `Other(u8)` catch-all. Serializes as a camelCase
/// string, or `{"other": n}`.
macro_rules! wire_enum {
    (
        $(#[$meta:meta])*
        pub enum $name:ident {
            $(
                $(#[$variant_meta:meta])*
                $variant:ident = $value:literal,
            )*
        }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[cfg_attr(
            feature = "serde",
            derive(serde::Serialize),
            serde(rename_all = "camelCase")
        )]
        pub enum $name {
            $(
                $(#[$variant_meta])*
                $variant,
            )*
            /// A value no source names.
            Other(u8),
        }

        impl $name {
            /// Wire value.
            pub const fn to_byte(self) -> u8 {
                match self {
                    $(Self::$variant => $value,)*
                    Self::Other(value) => value,
                }
            }

            /// Parses a wire value.
            pub const fn from_byte(value: u8) -> Self {
                match value {
                    $($value => Self::$variant,)*
                    other => Self::Other(other),
                }
            }
        }

        impl $crate::control::attributes::AttributeValue for $name {
            fn decode(
                param: &$crate::control::Param,
            ) -> Result<Self, $crate::control::MessageError> {
                param.as_u8().map(Self::from_byte)
            }

            fn encode(
                &self,
                id: u16,
            ) -> Result<$crate::control::Param, $crate::control::MessageError> {
                Ok($crate::control::Param::u8(id, self.to_byte()))
            }
        }
    };
}

pub(crate) use {attribute_message, attributes, wire_enum};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_accept_any_width_that_fits() {
        assert_eq!(u32::decode(&Param::u8(1, 7)), Ok(7));
        assert_eq!(u32::decode(&Param::u64(1, 0x1_0000)), Ok(0x1_0000));
        assert!(u8::decode(&Param::u16(1, 0x100)).is_err());
        assert!(u16::decode(&Param::blob(1, vec![1, 2, 3])).is_err());
        assert_eq!(u16::encode(&0x0102, 9), Ok(Param::blob(9, vec![1, 2])));
    }

    #[test]
    fn booleans_accept_flags() {
        assert_eq!(bool::decode(&Param::none(1)), Ok(true));
        assert_eq!(bool::decode(&Param::u8(1, 0)), Ok(false));
        assert!(bool::decode(&Param::u16(1, 1)).is_err());
    }

    #[test]
    fn strings_refuse_interior_nul() {
        assert!(String::from("a\0b").encode(1).is_err());
        assert_eq!(String::decode(&Param::utf8(1, "ab")), Ok("ab".into()));
    }

    #[test]
    fn slots_merge() {
        let mut single = Some(1u8);
        single.merge_slot(&None);
        assert_eq!(single, Some(1));
        single.merge_slot(&Some(2));
        assert_eq!(single, Some(2));
        let mut repeated = vec![1i16, 2];
        repeated.merge_slot(&Vec::new());
        assert_eq!(repeated, [1, 2]);
        repeated.merge_slot(&vec![3]);
        assert_eq!(repeated, [3]);
        let mut other = vec![Param::u8(40, 1), Param::u8(41, 1)];
        merge_other(&mut other, &[Param::u8(41, 2)]);
        assert_eq!(other, [Param::u8(40, 1), Param::u8(41, 2)]);
    }
}
