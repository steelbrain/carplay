//! Calls: CallStateUpdate (0x4155) and CommunicationsUpdate (0x4158). The subscriptions are
//! [`AttributeSubscription::call_state`](super::subscription::AttributeSubscription::call_state)
//! and
//! [`AttributeSubscription::communications`](super::subscription::AttributeSubscription::communications).
//!
//! Each CallStateUpdate describes one call and carries only the attributes that changed;
//! key calls by [`CallStateUpdate::call_uuid`] and [`merge`](CallStateUpdate::merge) updates
//! for the same call. A call whose status becomes
//! [`Disconnected`](CallStatus::Disconnected) has ended.

use super::attributes::{attribute_message, attributes, wire_enum};
use super::ids::{call_state as cs, communications as comm, msg};

wire_enum! {
    /// CallStateStatus (0x4155 parameter 2).
    pub enum CallStatus {
        /// 0: the call ended.
        Disconnected = 0,
        /// 1: outgoing call being placed.
        Sending = 1,
        /// 2: incoming call ringing.
        Ringing = 2,
        /// 3.
        Connecting = 3,
        /// 4.
        Active = 4,
        /// 5: on hold.
        Held = 5,
        /// 6.
        Disconnecting = 6,
    }
}

wire_enum! {
    /// CallStateDirection (0x4155 parameter 3).
    pub enum CallDirection {
        /// 1.
        Incoming = 1,
        /// 2.
        Outgoing = 2,
    }
}

wire_enum! {
    /// CallStateService (0x4155 parameter 8).
    pub enum CallService {
        /// 1: cellular telephony.
        Telephony = 1,
        /// 2.
        FaceTimeAudio = 2,
        /// 3.
        FaceTimeVideo = 3,
    }
}

wire_enum! {
    /// CallStateDisconnectReason (0x4155 parameter 11).
    pub enum DisconnectReason {
        /// 1.
        Declined = 1,
        /// 2.
        Failed = 2,
    }
}

attributes! {
    /// CallStateUpdate (0x4155): one call's changed attributes.
    pub struct CallStateUpdate {
        /// 0: the remote party's number or address.
        cs::REMOTE_ID => remote_id: Option<String>,
        /// 1: the contact name the device shows.
        cs::DISPLAY_NAME => display_name: Option<String>,
        /// 2.
        cs::STATUS => status: Option<CallStatus>,
        /// 3.
        cs::DIRECTION => direction: Option<CallDirection>,
        /// 4: identifies the call across updates.
        cs::CALL_UUID => call_uuid: Option<String>,
        /// 6.
        cs::ADDRESS_BOOK_ID => address_book_id: Option<String>,
        /// 7: the number's label, e.g. "mobile".
        cs::LABEL => label: Option<String>,
        /// 8.
        cs::SERVICE => service: Option<CallService>,
        /// 9.
        cs::IS_CONFERENCED => is_conferenced: Option<bool>,
        /// 10.
        cs::CONFERENCE_GROUP => conference_group: Option<u8>,
        /// 11.
        cs::DISCONNECT_REASON => disconnect_reason: Option<DisconnectReason>,
        /// 12: when the call started; one source reads it as seconds since 1970.
        cs::START_TIMESTAMP => start_timestamp: Option<u64>,
    }
}

attribute_message!(CallStateUpdate, msg::CALL_STATE_UPDATE, "0x4155");

attributes! {
    /// CommunicationsUpdate (0x4158): changed cellular and call-capability attributes.
    pub struct CommunicationsUpdate {
        /// 0: signal bars.
        comm::SIGNAL_STRENGTH => signal_strength: Option<u8>,
        /// 1: registration status (values not established).
        comm::REGISTRATION_STATUS => registration_status: Option<u8>,
        /// 2.
        comm::AIRPLANE_MODE_STATUS => airplane_mode_status: Option<bool>,
        /// 4.
        comm::CARRIER_NAME => carrier_name: Option<String>,
        /// 5.
        comm::CELLULAR_SUPPORTED => cellular_supported: Option<bool>,
        /// 6.
        comm::TELEPHONY_ENABLED => telephony_enabled: Option<bool>,
        /// 7.
        comm::FACETIME_AUDIO_ENABLED => facetime_audio_enabled: Option<bool>,
        /// 8.
        comm::FACETIME_VIDEO_ENABLED => facetime_video_enabled: Option<bool>,
        /// 9.
        comm::MUTE_STATUS => mute_status: Option<bool>,
        /// 10.
        comm::CURRENT_CALL_COUNT => current_call_count: Option<u8>,
        /// 11.
        comm::NEW_VOICEMAIL_COUNT => new_voicemail_count: Option<u8>,
        /// 12.
        comm::INITIATE_CALL_AVAILABLE => initiate_call_available: Option<bool>,
        /// 13.
        comm::END_AND_ACCEPT_AVAILABLE => end_and_accept_available: Option<bool>,
        /// 14.
        comm::HOLD_AND_ACCEPT_AVAILABLE => hold_and_accept_available: Option<bool>,
        /// 15.
        comm::SWAP_AVAILABLE => swap_available: Option<bool>,
        /// 16.
        comm::MERGE_AVAILABLE => merge_available: Option<bool>,
        /// 17.
        comm::HOLD_AVAILABLE => hold_available: Option<bool>,
    }
}

attribute_message!(CommunicationsUpdate, msg::COMMUNICATIONS_UPDATE, "0x4158");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::{Message, Param};

    /// A real iPhone's 0x4158 with no SIM card, as captured on a head unit.
    /// The carrier name is "无SIM卡" ("no SIM card").
    const IDLE_CAPTURE: &str = concat!(
        "404000644158000500000100050001060005000200000e0004e697a053494de58da1",
        "00000500050100050006010005000700000500080000050009000005000a000005",
        "000b000005000c010005000d000005000e000005000f0000050010000005001100",
    );

    #[test]
    fn parses_a_captured_communications_update_and_rebuilds_it() {
        let bytes = hex::decode(IDLE_CAPTURE).unwrap();
        let update = CommunicationsUpdate::from_message(&Message::decode(&bytes).unwrap()).unwrap();
        assert_eq!(
            update,
            CommunicationsUpdate {
                signal_strength: Some(1),
                registration_status: Some(6),
                airplane_mode_status: Some(false),
                carrier_name: Some("无SIM卡".into()),
                cellular_supported: Some(true),
                telephony_enabled: Some(true),
                facetime_audio_enabled: Some(false),
                facetime_video_enabled: Some(false),
                mute_status: Some(false),
                current_call_count: Some(0),
                new_voicemail_count: Some(0),
                initiate_call_available: Some(true),
                end_and_accept_available: Some(false),
                hold_and_accept_available: Some(false),
                swap_available: Some(false),
                merge_available: Some(false),
                hold_available: Some(false),
                other: Vec::new(),
            }
        );
        assert_eq!(update.to_message().unwrap().encode().unwrap(), bytes);
    }

    fn ringing() -> CallStateUpdate {
        CallStateUpdate {
            remote_id: Some("+15550100".into()),
            display_name: Some("Alex".into()),
            status: Some(CallStatus::Ringing),
            direction: Some(CallDirection::Incoming),
            call_uuid: Some("C-1".into()),
            service: Some(CallService::Telephony),
            start_timestamp: Some(1_700_000_000),
            ..CallStateUpdate::default()
        }
    }

    #[test]
    fn call_state_bytes() {
        let call = ringing();
        let bytes = call.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "404000404155",
                "000e00002b313535353031303000", // 0 "+15550100"
                "00090001416c657800",           // 1 "Alex"
                "0005000202",                   // 2 ringing
                "0005000301",                   // 3 incoming
                "00080004432d3100",             // 4 "C-1"
                "0005000801",                   // 8 telephony
                "000c000c000000006553f100",     // 12 start time
            ))
            .unwrap()
        );
        assert_eq!(
            CallStateUpdate::from_message(&Message::decode(&bytes).unwrap()),
            Ok(call)
        );
    }

    #[test]
    fn a_status_only_update_merges_into_the_call() {
        // A "no call" answer: status 0 only.
        let bytes = hex::decode("4040000b41550005000200").unwrap();
        let ended = CallStateUpdate::from_message(&Message::decode(&bytes).unwrap()).unwrap();
        assert_eq!(ended.status, Some(CallStatus::Disconnected));
        let mut call = ringing();
        call.merge(&ended);
        assert_eq!(call.status, Some(CallStatus::Disconnected));
        assert_eq!(call.display_name.as_deref(), Some("Alex"));
        assert_eq!(CallStatus::from_byte(9), CallStatus::Other(9));
        let unknown = Message::new(msg::CALL_STATE_UPDATE, vec![Param::u8(5, 1)]);
        assert_eq!(
            CallStateUpdate::from_message(&unknown).map(|c| c.other),
            Ok(vec![Param::u8(5, 1)])
        );
    }
}
