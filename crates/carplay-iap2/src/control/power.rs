//! PowerUpdate (0xAE01): the device's battery and charging state. The subscription is
//! [`AttributeSubscription::power`](super::subscription::AttributeSubscription::power).

use super::attributes::{attribute_message, attributes, wire_enum};
use super::ids::{msg, power as pw};

wire_enum! {
    /// BatteryChargingState (0xAE01 parameter 5). Names from one source.
    pub enum BatteryChargingState {
        /// 0.
        NotCharging = 0,
        /// 1.
        Charging = 1,
        /// 2: fully charged.
        Charged = 2,
    }
}

attributes! {
    /// PowerUpdate (0xAE01): changed power attributes. The accessory power mode is kept
    /// raw: no source names its values.
    pub struct PowerUpdate {
        /// 0: milliamperes the device may draw from the accessory.
        pw::MAXIMUM_CURRENT_DRAWN_FROM_ACCESSORY => maximum_current_drawn_from_accessory: Option<u16>,
        /// 1.
        pw::DEVICE_BATTERY_WILL_CHARGE_IF_POWER_IS_PRESENT => device_battery_will_charge_if_power_is_present: Option<bool>,
        /// 2.
        pw::ACCESSORY_POWER_MODE => accessory_power_mode: Option<u8>,
        /// 4.
        pw::IS_EXTERNAL_CHARGER_CONNECTED => is_external_charger_connected: Option<bool>,
        /// 5.
        pw::BATTERY_CHARGING_STATE => battery_charging_state: Option<BatteryChargingState>,
        /// 6: battery charge level (two bytes; one source reads it as a percentage).
        pw::BATTERY_CHARGE_LEVEL => battery_charge_level: Option<u16>,
    }
}

attribute_message!(PowerUpdate, msg::POWER_UPDATE, "0xAE01");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::Message;

    #[test]
    fn power_update_bytes() {
        let update = PowerUpdate {
            is_external_charger_connected: Some(false),
            battery_charging_state: Some(BatteryChargingState::NotCharging),
            battery_charge_level: Some(87),
            ..PowerUpdate::default()
        };
        let bytes = update.to_message().unwrap().encode().unwrap();
        assert_eq!(
            bytes.as_ref(),
            hex::decode(concat!(
                "40400016ae01",
                "0005000400",   // 4 no external charger
                "0005000500",   // 5 not charging
                "000600060057", // 6 level 87
            ))
            .unwrap()
        );
        assert_eq!(
            PowerUpdate::from_message(&Message::decode(&bytes).unwrap()),
            Ok(update)
        );
    }

    #[test]
    fn charging_states() {
        for (byte, state) in [
            ("00", BatteryChargingState::NotCharging),
            ("01", BatteryChargingState::Charging),
            ("02", BatteryChargingState::Charged),
            ("03", BatteryChargingState::Other(3)),
        ] {
            let bytes = hex::decode(format!("4040000bae0100050005{byte}")).unwrap();
            let update = PowerUpdate {
                battery_charging_state: Some(state),
                ..PowerUpdate::default()
            };
            assert_eq!(
                PowerUpdate::from_message(&Message::decode(&bytes).unwrap()),
                Ok(update.clone())
            );
            assert_eq!(update.to_message().unwrap().encode().unwrap(), bytes);
        }
    }
}
