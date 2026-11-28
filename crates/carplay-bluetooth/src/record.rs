//! UUIDs and SDP service records.
//!
//! BlueZ's `ProfileManager1.RegisterProfile` accepts a manual SDP record as XML (the
//! `ServiceRecord` option). BlueZ parses that XML verbatim (it does not substitute the
//! channel number into a user-supplied record), so the RFCOMM channel the profile listens
//! on has to be written into the record by the caller. [`iap2_service_record`] does that.
//!
//! BlueZ also puts the service class UUID of every registered record into the adapter's
//! extended inquiry response (EIR). [`carplay_service_record`] exists for that: it carries
//! the CarPlay UUID so phones see it while scanning.

use uuid::Uuid;

use crate::Error;

/// Service class UUID an accessory advertises for iAP2 over Bluetooth (RFCOMM).
///
/// The iPhone looks for this UUID in the accessory's SDP records (and in its extended
/// inquiry response) to find the RFCOMM channel that carries iAP2.
pub const IAP2_SERVICE_UUID: Uuid = Uuid::from_u128(0x0000_0000_deca_fade_deca_deaf_deca_caff);

/// Service class UUID of the iAP2 RFCOMM service on the iPhone (the device side).
///
/// After the first pairing the accessory reconnects by dialing this service on the phone.
pub const IAP2_DEVICE_UUID: Uuid = Uuid::from_u128(0x0000_0000_deca_fade_deca_deaf_deca_cafe);

/// The "CarPlay" UUID head units list in their EIR to advertise CarPlay support.
pub const CARPLAY_SERVICE_UUID: Uuid = Uuid::from_u128(0xec88_4348_cd41_40a2_9727_575d_50bf_1fd3);

/// Default SDP service name of the iAP2 record.
pub const DEFAULT_SERVICE_NAME: &str = "Wireless iAP";

/// SDP service name of the CarPlay record.
pub const CARPLAY_SERVICE_NAME: &str = "CarPlay";

/// Lowest RFCOMM server channel.
pub const MIN_RFCOMM_CHANNEL: u8 = 1;

/// Highest RFCOMM server channel.
pub const MAX_RFCOMM_CHANNEL: u8 = 30;

/// Longest service name accepted by [`iap2_service_record`], in bytes.
///
/// The SDP text type allows more, but a short name keeps the record (and the SDP response
/// that carries it) small. The default is [`DEFAULT_SERVICE_NAME`].
pub const MAX_SERVICE_NAME_LEN: usize = 64;

/// Builds the BlueZ SDP XML record for the iAP2 RFCOMM server.
///
/// The record contains:
///
/// - `0x0001` ServiceClassIDList: [`IAP2_SERVICE_UUID`]
/// - `0x0004` ProtocolDescriptorList: L2CAP (`0x0100`), then RFCOMM (`0x0003`) with `channel`
/// - `0x0005` BrowseGroupList: PublicBrowseRoot (`0x1002`)
/// - `0x0006` LanguageBaseAttributeIDList: English (`0x656e`), UTF-8 (`0x006a`), base `0x0100`
/// - `0x0100` ServiceName: `service_name`
///
/// No ServiceRecordHandle (`0x0000`) is included; BlueZ assigns one when it adds the record.
///
/// # Errors
///
/// [`Error::InvalidChannel`] if `channel` is outside 1..=30, and
/// [`Error::InvalidServiceName`] if `service_name` is empty, longer than
/// [`MAX_SERVICE_NAME_LEN`] bytes, or contains control characters.
pub fn iap2_service_record(channel: u8, service_name: &str) -> Result<String, Error> {
    validate_channel(channel)?;
    validate_service_name(service_name)?;

    let uuid = IAP2_SERVICE_UUID.hyphenated();
    let name = xml_escape(service_name);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001">
    <sequence>
      <uuid value="{uuid}" />
    </sequence>
  </attribute>
  <attribute id="0x0004">
    <sequence>
      <sequence>
        <uuid value="0x0100" />
      </sequence>
      <sequence>
        <uuid value="0x0003" />
        <uint8 value="0x{channel:02x}" />
      </sequence>
    </sequence>
  </attribute>
  <attribute id="0x0005">
    <sequence>
      <uuid value="0x1002" />
    </sequence>
  </attribute>
  <attribute id="0x0006">
    <sequence>
      <uint16 value="0x656e" />
      <uint16 value="0x006a" />
      <uint16 value="0x0100" />
    </sequence>
  </attribute>
  <attribute id="0x0100">
    <text value="{name}" />
  </attribute>
</record>
"#
    ))
}

/// Builds a minimal SDP XML record whose only purpose is to put [`CARPLAY_SERVICE_UUID`]
/// into the adapter's EIR.
///
/// The record contains:
///
/// - `0x0001` ServiceClassIDList: [`CARPLAY_SERVICE_UUID`]
/// - `0x0005` BrowseGroupList: PublicBrowseRoot (`0x1002`)
/// - `0x0006` LanguageBaseAttributeIDList: English (`0x656e`), UTF-8 (`0x006a`), base `0x0100`
/// - `0x0100` ServiceName: `service_name`
///
/// It has no ProtocolDescriptorList: nothing connects to it. (Some head units add an RFCOMM
/// channel to this record; no known source shows an iPhone connecting to it.)
///
/// # Errors
///
/// [`Error::InvalidServiceName`] if `service_name` is empty, longer than
/// [`MAX_SERVICE_NAME_LEN`] bytes, or contains control characters.
pub fn carplay_service_record(service_name: &str) -> Result<String, Error> {
    validate_service_name(service_name)?;

    let uuid = CARPLAY_SERVICE_UUID.hyphenated();
    let name = xml_escape(service_name);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001">
    <sequence>
      <uuid value="{uuid}" />
    </sequence>
  </attribute>
  <attribute id="0x0005">
    <sequence>
      <uuid value="0x1002" />
    </sequence>
  </attribute>
  <attribute id="0x0006">
    <sequence>
      <uint16 value="0x656e" />
      <uint16 value="0x006a" />
      <uint16 value="0x0100" />
    </sequence>
  </attribute>
  <attribute id="0x0100">
    <text value="{name}" />
  </attribute>
</record>
"#
    ))
}

/// Checks that `channel` is a valid RFCOMM server channel (1..=30).
pub(crate) fn validate_channel(channel: u8) -> Result<(), Error> {
    if (MIN_RFCOMM_CHANNEL..=MAX_RFCOMM_CHANNEL).contains(&channel) {
        Ok(())
    } else {
        Err(Error::InvalidChannel(channel))
    }
}

/// RFCOMM channels BlueZ assigns to its built-in profiles when another program registers
/// them without an explicit channel (DUN 1, SPP 3, HSP HS 6, HFP HF 7, OPP 9, FTP 10,
/// BIP 11, HSP AG 12, HFP AG 13, SYNC 14, PBAP 15, MAS 16, MNS 17; `src/profile.c`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const BLUEZ_DEFAULT_CHANNELS: [u8; 13] = [1, 3, 6, 7, 9, 10, 11, 12, 13, 14, 15, 16, 17];

/// Order in which to try RFCOMM channels when none is configured: channels BlueZ's
/// built-in profiles do not claim first, then the rest.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn candidate_channels() -> impl Iterator<Item = u8> {
    let all = MIN_RFCOMM_CHANNEL..=MAX_RFCOMM_CHANNEL;
    let free = all.clone().filter(|c| !BLUEZ_DEFAULT_CHANNELS.contains(c));
    let reserved = all.filter(|c| BLUEZ_DEFAULT_CHANNELS.contains(c));
    free.chain(reserved)
}

fn validate_service_name(name: &str) -> Result<(), Error> {
    let reason = if name.is_empty() {
        "it is empty"
    } else if name.len() > MAX_SERVICE_NAME_LEN {
        "it is longer than 64 bytes"
    } else if name.chars().any(char::is_control) {
        "it contains control characters"
    } else {
        return Ok(());
    };
    Err(Error::InvalidServiceName {
        name: name.to_owned(),
        reason,
    })
}

/// Escapes the five XML special characters for use inside a double-quoted attribute value.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXPECTED_CHANNEL_5: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001">
    <sequence>
      <uuid value="00000000-deca-fade-deca-deafdecacaff" />
    </sequence>
  </attribute>
  <attribute id="0x0004">
    <sequence>
      <sequence>
        <uuid value="0x0100" />
      </sequence>
      <sequence>
        <uuid value="0x0003" />
        <uint8 value="0x05" />
      </sequence>
    </sequence>
  </attribute>
  <attribute id="0x0005">
    <sequence>
      <uuid value="0x1002" />
    </sequence>
  </attribute>
  <attribute id="0x0006">
    <sequence>
      <uint16 value="0x656e" />
      <uint16 value="0x006a" />
      <uint16 value="0x0100" />
    </sequence>
  </attribute>
  <attribute id="0x0100">
    <text value="Wireless iAP" />
  </attribute>
</record>
"#;

    #[test]
    fn uuid_string_form() {
        assert_eq!(
            IAP2_SERVICE_UUID.hyphenated().to_string(),
            "00000000-deca-fade-deca-deafdecacaff"
        );
        assert_eq!(
            IAP2_SERVICE_UUID.as_bytes(),
            &[
                0x00, 0x00, 0x00, 0x00, 0xde, 0xca, 0xfa, 0xde, 0xde, 0xca, 0xde, 0xaf, 0xde, 0xca,
                0xca, 0xff
            ]
        );
    }

    #[test]
    fn other_uuids_string_form() {
        assert_eq!(
            IAP2_DEVICE_UUID.hyphenated().to_string(),
            "00000000-deca-fade-deca-deafdecacafe"
        );
        assert_eq!(
            CARPLAY_SERVICE_UUID.hyphenated().to_string(),
            "ec884348-cd41-40a2-9727-575d50bf1fd3"
        );
    }

    #[test]
    fn carplay_record_is_byte_exact() {
        let xml = carplay_service_record(CARPLAY_SERVICE_NAME).unwrap();
        assert_eq!(
            xml,
            r#"<?xml version="1.0" encoding="UTF-8" ?>
<record>
  <attribute id="0x0001">
    <sequence>
      <uuid value="ec884348-cd41-40a2-9727-575d50bf1fd3" />
    </sequence>
  </attribute>
  <attribute id="0x0005">
    <sequence>
      <uuid value="0x1002" />
    </sequence>
  </attribute>
  <attribute id="0x0006">
    <sequence>
      <uint16 value="0x656e" />
      <uint16 value="0x006a" />
      <uint16 value="0x0100" />
    </sequence>
  </attribute>
  <attribute id="0x0100">
    <text value="CarPlay" />
  </attribute>
</record>
"#
        );
        assert!(!xml.contains("0x0003"), "no RFCOMM protocol descriptor");
        assert!(matches!(
            carplay_service_record(""),
            Err(Error::InvalidServiceName { .. })
        ));
    }

    #[test]
    fn record_is_byte_exact() {
        let xml = iap2_service_record(5, DEFAULT_SERVICE_NAME).unwrap();
        assert_eq!(xml, EXPECTED_CHANNEL_5);
    }

    #[test]
    fn channel_is_two_hex_digits() {
        let xml = iap2_service_record(1, DEFAULT_SERVICE_NAME).unwrap();
        assert!(xml.contains(r#"<uint8 value="0x01" />"#));
        let xml = iap2_service_record(30, DEFAULT_SERVICE_NAME).unwrap();
        assert!(xml.contains(r#"<uint8 value="0x1e" />"#));
        // Exactly one channel element, and only the channel differs between records.
        assert_eq!(xml.matches("<uint8 ").count(), 1);
        assert_eq!(
            xml.replace("0x1e", "0x05"),
            EXPECTED_CHANNEL_5,
            "records for different channels differ only in the channel value"
        );
    }

    #[test]
    fn rejects_out_of_range_channels() {
        for channel in [0, 31, 255] {
            assert!(matches!(
                iap2_service_record(channel, DEFAULT_SERVICE_NAME),
                Err(Error::InvalidChannel(c)) if c == channel
            ));
        }
    }

    #[test]
    fn escapes_service_name() {
        let xml = iap2_service_record(3, r#"Tom & Jerry's <"Car">"#).unwrap();
        assert!(xml.contains(r#"<text value="Tom &amp; Jerry&apos;s &lt;&quot;Car&quot;&gt;" />"#));
        assert!(!xml.contains("Jerry's"));
    }

    #[test]
    fn keeps_non_ascii_service_name() {
        let xml = iap2_service_record(3, "Väinö's Auto").unwrap();
        assert!(xml.contains(r#"<text value="Väinö&apos;s Auto" />"#));
    }

    #[test]
    fn rejects_bad_service_names() {
        let long = "x".repeat(MAX_SERVICE_NAME_LEN + 1);
        for name in ["", "a\nb", "nul\0", long.as_str()] {
            assert!(
                matches!(
                    iap2_service_record(3, name),
                    Err(Error::InvalidServiceName { .. })
                ),
                "{name:?} should be rejected"
            );
        }
        let max = "x".repeat(MAX_SERVICE_NAME_LEN);
        assert!(iap2_service_record(3, &max).is_ok());
    }

    #[test]
    fn candidate_channels_cover_all_once_reserved_last() {
        let order: Vec<u8> = candidate_channels().collect();
        let mut sorted = order.clone();
        sorted.sort_unstable();
        assert_eq!(sorted, (1..=30).collect::<Vec<u8>>());
        assert_eq!(&order[..4], &[2, 4, 5, 8]);
        let first_reserved = order
            .iter()
            .position(|c| BLUEZ_DEFAULT_CHANNELS.contains(c))
            .unwrap();
        assert!(
            order[first_reserved..]
                .iter()
                .all(|c| BLUEZ_DEFAULT_CHANNELS.contains(c))
        );
    }

    #[test]
    fn element_balance() {
        // Cheap well-formedness check: every opened container element is closed.
        let xml = iap2_service_record(7, DEFAULT_SERVICE_NAME).unwrap();
        for tag in ["record", "attribute", "sequence"] {
            let opens =
                xml.matches(&format!("<{tag}>")).count() + xml.matches(&format!("<{tag} ")).count();
            let closes = xml.matches(&format!("</{tag}>")).count();
            assert_eq!(opens, closes, "unbalanced <{tag}>");
        }
    }
}
