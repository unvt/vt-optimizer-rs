use std::io::Read;
use vt_optimizer::pmtiles::{encode_internal_bytes, encode_tile_payload_pmtiles};

#[test]
fn writers_use_pmtiles_v3_compression_codes() {
    let source = b"sample payload";
    for code in 1..=3 {
        for encoded in [
            encode_internal_bytes(source, code).unwrap(),
            encode_tile_payload_pmtiles(source, code).unwrap(),
        ] {
            let mut bytes = Vec::new();
            match code {
                1 => bytes = encoded,
                2 => {
                    flate2::read::GzDecoder::new(encoded.as_slice())
                        .read_to_end(&mut bytes)
                        .unwrap();
                }
                3 => {
                    brotli::Decompressor::new(encoded.as_slice(), 4096)
                        .read_to_end(&mut bytes)
                        .unwrap();
                }
                _ => unreachable!(),
            }
            assert_eq!(bytes, source);
        }
    }
}
