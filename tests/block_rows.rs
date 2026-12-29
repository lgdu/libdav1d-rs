// SPDX-License-Identifier: BSD-2-Clause
#![cfg(feature = "bitdepth_8")]

use rav1d::{Decoder, Picture, PlanarImageComponent::*, Rav1dResult, Settings};

// Generate with ffmpeg -f lavfi -i testsrc2=size=258x258:rate=30 -frames:v 6
// -pix_fmt yuv420p -c:v libaom-av1 -threads 1 -tiles 2x2 -cpu-used 6 -g 6
// -crf 40 -b:v 0 -f ivf tests/fixtures/partition.ivf
// This stream spans four tiles with partial superblocks on both axes and
// reuses the frame contexts across inter frames.
fn decode(threads: u32, delay: u32) -> Rav1dResult<Vec<u8>> {
    let mut settings = Settings::new();
    settings.set_n_threads(threads);
    settings.set_max_frame_delay(delay);
    let mut decoder = Decoder::with_settings(&settings)?;
    let mut output = Vec::new();
    let mut write = |picture: Picture| -> Rav1dResult {
        for plane in [Y, U, V] {
            for row in picture.plane_rows(plane) {
                output.extend_from_slice(row);
            }
        }
        Ok(())
    };
    let mut data = &include_bytes!("fixtures/partition.ivf")[32..];
    while !data.is_empty() {
        let size = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
        let pts = i64::from_le_bytes(data[4..12].try_into().unwrap());
        let (packet, rest) = data[12..].split_at(size);
        decoder.decode_packet(packet.into(), Some(pts), &mut write)?;
        data = rest;
    }
    decoder.finish(write)?;
    Ok(output)
}

#[test]
fn tiled_block_replay_matches_single_pass() -> Rav1dResult {
    let reference = decode(1, 1)?;
    assert_eq!(reference.len(), 6 * (258 * 258 + 2 * 129 * 129));
    // FNV-1a of visible YUV samples decoded by libdav1d 1.5.1.
    let checksum = reference.iter().fold(0xcbf29ce484222325_u64, |h, &byte| {
        (h ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    });
    assert_eq!(checksum, 0x4f1f198d1c5915dd);
    for (threads, delay) in [(2, 2), (4, 2), (4, 4)] {
        let decoded = decode(threads, delay)?;
        assert!(decoded == reference, "threads={threads}, delay={delay}");
    }
    Ok(())
}
