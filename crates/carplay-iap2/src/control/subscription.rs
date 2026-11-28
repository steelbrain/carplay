//! Flat subscription requests: StartCallStateUpdates (0x4154), StartCommunicationsUpdates
//! (0x4157) and StartPowerUpdates (0xAE00) carry one empty parameter per attribute the
//! device should report; their Stop messages (0x4156, 0x4159, 0xAE02) carry none.

use super::ids::{call_state as cs, communications as comm, msg, power as pw};
use super::{Message, Param};

/// Call state attributes [`AttributeSubscription::call_state`] asks for: every known one
/// (0-4, 6-12).
pub const STANDARD_CALL_STATE_ATTRIBUTES: [u16; 12] = [
    cs::REMOTE_ID,
    cs::DISPLAY_NAME,
    cs::STATUS,
    cs::DIRECTION,
    cs::CALL_UUID,
    cs::ADDRESS_BOOK_ID,
    cs::LABEL,
    cs::SERVICE,
    cs::IS_CONFERENCED,
    cs::CONFERENCE_GROUP,
    cs::DISCONNECT_REASON,
    cs::START_TIMESTAMP,
];

/// Communications attributes [`AttributeSubscription::communications`] asks for: every
/// known one (0-2, 4-17).
pub const STANDARD_COMMUNICATIONS_ATTRIBUTES: [u16; 17] = [
    comm::SIGNAL_STRENGTH,
    comm::REGISTRATION_STATUS,
    comm::AIRPLANE_MODE_STATUS,
    comm::CARRIER_NAME,
    comm::CELLULAR_SUPPORTED,
    comm::TELEPHONY_ENABLED,
    comm::FACETIME_AUDIO_ENABLED,
    comm::FACETIME_VIDEO_ENABLED,
    comm::MUTE_STATUS,
    comm::CURRENT_CALL_COUNT,
    comm::NEW_VOICEMAIL_COUNT,
    comm::INITIATE_CALL_AVAILABLE,
    comm::END_AND_ACCEPT_AVAILABLE,
    comm::HOLD_AND_ACCEPT_AVAILABLE,
    comm::SWAP_AVAILABLE,
    comm::MERGE_AVAILABLE,
    comm::HOLD_AVAILABLE,
];

/// Power attributes [`AttributeSubscription::power`] asks for: every known one (0-2, 4-6).
pub const STANDARD_POWER_ATTRIBUTES: [u16; 6] = [
    pw::MAXIMUM_CURRENT_DRAWN_FROM_ACCESSORY,
    pw::DEVICE_BATTERY_WILL_CHARGE_IF_POWER_IS_PRESENT,
    pw::ACCESSORY_POWER_MODE,
    pw::IS_EXTERNAL_CHARGER_CONNECTED,
    pw::BATTERY_CHARGING_STATE,
    pw::BATTERY_CHARGE_LEVEL,
];

/// A flat subscription request: the message ID and the attribute IDs, each sent as an
/// empty parameter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeSubscription {
    /// 0x4154, 0x4157 or 0xAE00.
    pub message_id: u16,
    /// Attribute IDs, in order.
    pub attributes: Vec<u16>,
}

impl AttributeSubscription {
    /// StartCallStateUpdates (0x4154) for [`STANDARD_CALL_STATE_ATTRIBUTES`].
    pub fn call_state() -> Self {
        Self {
            message_id: msg::START_CALL_STATE_UPDATES,
            attributes: STANDARD_CALL_STATE_ATTRIBUTES.to_vec(),
        }
    }

    /// StartCommunicationsUpdates (0x4157) for [`STANDARD_COMMUNICATIONS_ATTRIBUTES`].
    pub fn communications() -> Self {
        Self {
            message_id: msg::START_COMMUNICATIONS_UPDATES,
            attributes: STANDARD_COMMUNICATIONS_ATTRIBUTES.to_vec(),
        }
    }

    /// StartPowerUpdates (0xAE00) for [`STANDARD_POWER_ATTRIBUTES`].
    pub fn power() -> Self {
        Self {
            message_id: msg::START_POWER_UPDATES,
            attributes: STANDARD_POWER_ATTRIBUTES.to_vec(),
        }
    }

    /// Builds the message.
    pub fn to_message(&self) -> Message {
        Message::new(
            self.message_id,
            self.attributes.iter().map(|&id| Param::none(id)).collect(),
        )
    }

    /// Reads any flat subscription message: its ID and parameter IDs.
    pub fn from_message(message: &Message) -> Self {
        Self {
            message_id: message.id,
            attributes: message.params.iter().map(|param| param.id).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subscription_bytes() {
        let power = AttributeSubscription::power();
        let bytes = power.to_message().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "4040001eae00",
                "000400000004000100040002000400040004000500040006",
            ))
            .unwrap()
        );
        assert_eq!(
            AttributeSubscription::from_message(&Message::decode(&bytes).unwrap()),
            power
        );
        let calls = AttributeSubscription::call_state().to_message();
        assert_eq!(calls.id, 0x4154);
        assert_eq!(
            calls.params.iter().map(|p| p.id).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 6, 7, 8, 9, 10, 11, 12]
        );
        assert!(calls.params.iter().all(|p| p.data.is_empty()));
        let communications = AttributeSubscription::communications().to_message();
        assert_eq!(communications.id, 0x4157);
        assert_eq!(communications.params.len(), 17);
    }
}
