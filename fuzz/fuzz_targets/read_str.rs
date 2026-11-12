#![no_main]

use libfuzzer_sys::fuzz_target;

// The text reader on its own, for the inputs that are valid text: the fuzzer's bytes as (lossy) UTF-8.
fuzz_target!(|data: &[u8]| {
    let text = String::from_utf8_lossy(data);
    let _ = undxf::read_str_with_header(&text);
});
