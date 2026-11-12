#![no_main]

use libfuzzer_sys::fuzz_target;

// The call a consumer makes: whatever the bytes are, reading them ends with a drawing or with an error -- never with a panic, never by running on.
fuzz_target!(|data: &[u8]| {
    let _ = undxf::read_bytes_with_header(data);
});
