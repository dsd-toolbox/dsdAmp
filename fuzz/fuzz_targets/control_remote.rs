//! Control-transport frames. A length above the cap is an error. A frame that decodes must
//! encode back to itself, and a command it carries is refused or becomes a player command that
//! goes back on the wire with its values in range.
#![no_main]

use dsdamp_control::remote::{Decoder, Frame, encode, from_command, to_command};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let mut dec = Decoder::new();
    let Ok(frames) = dec.push(data) else {
        return;
    };
    let mut buf = Vec::new();
    for frame in frames {
        buf.clear();
        encode(&frame, &mut buf).expect("a decoded frame encodes");
        let again = Decoder::new().push(&buf).expect("an encoded frame decodes");
        assert_eq!(again, vec![frame.clone()]);
        if let Frame::Cmd { cmd } = frame {
            if let Ok(command) = to_command(cmd) {
                let wire = from_command(command.clone()).expect("a carried command has a wire form");
                assert_eq!(to_command(wire).expect("its values are in range"), command);
            }
        }
    }
});
