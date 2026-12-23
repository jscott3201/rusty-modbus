//! Read Device Identification (V1.1b3, §6.21).

use rusty_modbus_core::server::{Destination, DeviceIdentification};

use crate::support::{Device, UNIT_ID, ask};

/// Object 0x03 is missing between others.
fn regular() -> DeviceIdentification<'static> {
    let mut identification = DeviceIdentification::new("Acme", "P-7", "1.2");
    identification.product_name = Some("Pump");
    identification.user_application_name = Some("");
    identification
}

fn identify(access: u8, object: u8, identification: &DeviceIdentification<'_>) -> Vec<u8> {
    let mut device = Device::default();
    let pdu = [0x2B, 0x0E, access, object];
    let destination = Destination::Unit(UNIT_ID);
    let answer = ask(&mut device, &pdu, destination, Some(identification));
    assert_eq!(device.calls, [""; 0]);
    answer.expect("an answer is due")
}

fn object(id: u8, text: &str) -> Vec<u8> {
    let len = u8::try_from(text.len()).unwrap();
    [&[id, len], text.as_bytes()].concat()
}

/// An answer with this header after the type, and these objects.
fn answer(header: [u8; 5], objects: &[Vec<u8>]) -> Vec<u8> {
    [&[0x2B, 0x0E][..], &header, &objects.concat()].concat()
}

#[test]
fn a_stream_has_the_objects_of_its_level() {
    let basic = [object(0, "Acme"), object(1, "P-7"), object(2, "1.2")];
    let all = [&basic[..], &[object(4, "Pump"), object(6, "")]].concat();

    assert_eq!(
        identify(1, 0, &regular()),
        answer([1, 0x82, 0, 0, 3], &basic)
    );
    assert_eq!(identify(2, 0, &regular()), answer([2, 0x82, 0, 0, 5], &all));
    // The device has no extended objects, so it answers with what it has.
    assert_eq!(identify(3, 0, &regular()), answer([3, 0x82, 0, 0, 5], &all));

    let only_basic = DeviceIdentification::new("Acme", "P-7", "1.2");
    for access in 1..=3 {
        assert_eq!(
            identify(access, 0, &only_basic),
            answer([access, 0x81, 0, 0, 3], &basic)
        );
    }
}

/// Each optional object alone makes the level regular, and has its own id.
#[test]
fn every_optional_object_is_found() {
    type Text = for<'a, 'b> fn(&'a mut DeviceIdentification<'b>) -> &'a mut Option<&'b str>;
    let objects: [(u8, Text); 4] = [
        (3, |identification| &mut identification.vendor_url),
        (4, |identification| &mut identification.product_name),
        (5, |identification| &mut identification.model_name),
        (6, |identification| {
            &mut identification.user_application_name
        }),
    ];
    for (id, text) in objects {
        let mut identification = DeviceIdentification::new("Acme", "P-7", "1.2");
        *text(&mut identification) = Some("x");
        assert_eq!(
            identify(4, id, &identification),
            answer([4, 0x82, 0, 0, 1], &[object(id, "x")])
        );
    }
}

#[test]
fn a_stream_starts_at_the_object_that_is_asked_for() {
    assert_eq!(
        identify(2, 2, &regular()),
        answer(
            [2, 0x82, 0, 0, 3],
            &[object(2, "1.2"), object(4, "Pump"), object(6, "")]
        )
    );
    // Objects that are missing, or not in this level, start it again.
    for (access, asked, count) in [(2, 3, 5), (2, 7, 5), (2, 0x80, 5), (1, 4, 3), (1, 0xFF, 3)] {
        let answer = identify(access, asked, &regular());
        assert_eq!(answer[2..9], [access, 0x82, 0, 0, count, 0, 4]);
    }
}

#[test]
fn a_single_object_is_answered_alone_or_refused() {
    assert_eq!(
        identify(4, 1, &regular()),
        answer([4, 0x82, 0, 0, 1], &[object(1, "P-7")])
    );
    for missing in [3, 5, 7, 0x80, 0xFF] {
        assert_eq!(identify(4, missing, &regular()), [0xAB, 0x02]);
    }
}

/// Follows the answers from object to object, as a client does.
#[test]
fn a_long_identification_takes_several_requests() {
    let (vendor, url, application) = ("v".repeat(120), "u".repeat(112), "a".repeat(244));
    let mut identification = DeviceIdentification::new(&vendor, "P-7", "1.2");
    identification.vendor_url = Some(&url);
    identification.model_name = Some("M");
    identification.user_application_name = Some(&application);

    // The first answer has 253 bytes with the URL, and no room for the model name.
    let first = [
        object(0, &vendor),
        object(1, "P-7"),
        object(2, "1.2"),
        object(3, &url),
    ];
    let first = answer([2, 0x82, 0xFF, 5, 4], &first);
    assert_eq!(first.len(), 7 + 122 + 5 + 5 + 114);
    assert_eq!(first.len(), 253);
    assert_eq!(identify(2, 0, &identification), first);
    assert_eq!(
        identify(2, 5, &identification),
        answer([2, 0x82, 0xFF, 6, 1], &[object(5, "M")])
    );
    // The longest text fills an answer.
    let last = answer([2, 0x82, 0, 0, 1], &[object(6, &application)]);
    assert_eq!(last.len(), 253);
    assert_eq!(identify(2, 6, &identification), last);

    // One more byte moves the URL to the next answer.
    let url = "u".repeat(113);
    identification.vendor_url = Some(&url);
    assert_eq!(identify(2, 0, &identification)[4..7], [0xFF, 3, 3]);
}

#[test]
fn a_text_that_never_fits_is_a_failure_of_the_device() {
    let long = "x".repeat(245);
    let mut identification = regular();
    identification.model_name = Some(&long);

    // Only for requests that cover it.
    assert_eq!(identify(4, 5, &identification), [0xAB, 0x04]);
    assert_eq!(identify(2, 0, &identification), [0xAB, 0x04]);
    assert_eq!(identify(2, 6, &identification), [0xAB, 0x04]);
    assert_eq!(identify(3, 0, &identification), [0xAB, 0x04]);
    assert_eq!(identify(1, 0, &identification)[6], 3);
    assert_eq!(identify(4, 0, &identification)[6], 1);
}

/// A text is not always ASCII, and its length is that of its bytes.
#[test]
fn a_text_is_counted_in_bytes() {
    let [fits, too_long] = [122, 123].map(|count| "é".repeat(count));
    let mut identification = regular();
    identification.model_name = Some(&fits);
    assert_eq!(
        identify(4, 5, &identification),
        answer([4, 0x82, 0, 0, 1], &[object(5, &fits)])
    );
    identification.model_name = Some(&too_long);
    assert_eq!(identify(4, 5, &identification), [0xAB, 0x04]);
}

#[test]
fn a_bad_request_is_refused_with_and_without_identification() {
    let destination = Destination::Unit(UNIT_ID);
    for identification in [None, Some(&regular())] {
        for (pdu, code) in [
            (&[0x2B, 0x0E][..], 0x03),
            (&[0x2B, 0x0E, 1], 0x03),
            (&[0x2B, 0x0E, 1, 0, 0], 0x03),
            (&[0x2B, 0x0E, 0, 0], 0x03),
            (&[0x2B, 0x0E, 5, 0], 0x03),
            (&[0x2B, 0x0D, 0, 0], 0x01),
            (&[0x2B, 0x0F, 0, 0], 0x01),
        ] {
            let answer = ask(&mut Device::default(), pdu, destination, identification);
            assert_eq!(answer, Some(vec![0xAB, code]), "{pdu:x?}");
        }
    }
    for access in 1..=4 {
        let pdu = [0x2B, 0x0E, access, 0];
        let answer = ask(&mut Device::default(), &pdu, destination, None);
        assert_eq!(answer, Some(vec![0xAB, 0x01]));
    }
}
