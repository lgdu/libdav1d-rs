// SPDX-License-Identifier: BSD-2-Clause
#![cfg(feature = "bitdepth_8")]

use rav1d::{Decoder, Picture, PlanarImageComponent::*, Rav1dResult, Settings};

#[derive(PartialEq, Eq)]
struct Output {
    sizes: Vec<(u32, u32)>,
    yuv: Vec<u8>,
}

impl Output {
    fn checksum(&self) -> u64 {
        self.yuv.iter().fold(0xcbf29ce484222325_u64, |h, &byte| {
            (h ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        })
    }
}

fn decode(ivf: &[u8], threads: u32, delay: u32) -> Rav1dResult<Output> {
    let mut settings = Settings::new();
    settings.set_n_threads(threads);
    settings.set_max_frame_delay(delay);
    let mut decoder = Decoder::with_settings(&settings)?;
    let mut output = Output {
        sizes: Vec::new(),
        yuv: Vec::new(),
    };
    let mut write = |picture: Picture| -> Rav1dResult {
        output.sizes.push((picture.width(), picture.height()));
        for plane in [Y, U, V] {
            for row in picture.plane_rows(plane) {
                output.yuv.extend_from_slice(row);
            }
        }
        Ok(())
    };
    let mut data = &ivf[32..];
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

// Generate with ffmpeg -f lavfi -i testsrc2=size=258x258:rate=30 -frames:v 6
// -pix_fmt yuv420p -c:v libaom-av1 -threads 1 -tiles 2x2 -cpu-used 6 -g 6
// -crf 40 -b:v 0 -f ivf tests/fixtures/partition.ivf
// This stream spans four tiles with partial superblocks on both axes and
// reuses the frame contexts across inter frames.
#[test]
fn tiled_block_replay_matches_single_pass() -> Rav1dResult {
    let ivf = include_bytes!("fixtures/partition.ivf");
    let reference = decode(ivf, 1, 1)?;
    assert_eq!(reference.sizes, [(258, 258); 6]);
    assert_eq!(reference.yuv.len(), 6 * (258 * 258 + 2 * 129 * 129));
    // FNV-1a of visible YUV samples decoded by libdav1d 1.5.1.
    assert_eq!(reference.checksum(), 0x4f1f198d1c5915dd);
    for (threads, delay) in [(2, 2), (4, 2), (4, 4)] {
        let decoded = decode(ivf, threads, delay)?;
        assert!(decoded == reference, "threads={threads}, delay={delay}");
    }
    Ok(())
}

// ffmpeg -v error -f lavfi -i testsrc2=size=130x98:rate=30 -frames:v 12
//   -pix_fmt yuv420p -f yuv4mpegpipe - | aomenc --ivf --good --cpu-used=4
//   --threads=1 --passes=1 --lag-in-frames=0 --kf-max-dist=30 --end-usage=q
//   --cq-level=36 --resize-mode=2 -o tests/fixtures/resized.ivf -
// libaom 3.12.1. A single key frame followed by 11 inter frames, with
// ten resolution changes, odd chroma dimensions and partial edge blocks.
#[test]
fn scaled_inter_prediction_matches_aosp() -> Rav1dResult {
    let ivf = include_bytes!("fixtures/resized.ivf");
    let reference = decode(ivf, 1, 1)?;
    assert_eq!(
        reference.sizes,
        [
            (87, 65),
            (69, 52),
            (95, 71),
            (80, 60),
            (87, 65),
            (69, 52),
            (95, 71),
            (80, 60),
            (130, 98),
            (87, 65),
            (87, 65),
            (104, 78),
        ]
    );
    // FNV-1a over the visible YUV output of AOSP libdav1d 0069f16a.
    assert_eq!(reference.checksum(), 0x0c58d5dbe973fe9d);
    for (threads, delay) in [(4, 1), (4, 2)] {
        let decoded = decode(ivf, threads, delay)?;
        assert!(decoded == reference, "threads={threads}, delay={delay}");
    }
    Ok(())
}

// FNV-1a over visible Y, U and V from AOSP libdav1d 0069f16.
// ffmpeg -f lavfi -i testsrc2=size=160x120:rate=30 -frames:v 12 -c:v libaom-av1
//   -threads 1 -cpu-used 2 -g 30 -crf 28 -b:v 0 -aom-params enable-obmc=1 -f ivf obmc.ivf
// ffmpeg -f lavfi -i 'testsrc2=size=134x98:rate=30,format=yuv444p,crop=133:97:1:1'
//   -frames:v 10 -c:v libaom-av1 -threads 1 -cpu-used 4 -g 30 -crf 26 -b:v 0 -f ivf tiny444.ivf
#[test]
fn small_inter_predictors_match_aosp() -> Rav1dResult {
    // In 4:2:0, 8x8 OBMC omits the top chroma overlap and sub-8x8
    // predictors can need a separate filter for each chroma quadrant.
    // In 4:4:4 even a 4x4 block can predict all three planes directly.
    let cases = [
        (
            include_bytes!("fixtures/obmc.ivf").as_slice(),
            (160, 120),
            12,
            0x3848be200d6946ff,
        ),
        (
            include_bytes!("fixtures/tiny444.ivf").as_slice(),
            (133, 97),
            10,
            0xf844b683650a117a,
        ),
    ];
    for (ivf, size, frames, expected) in cases {
        let reference = decode(ivf, 1, 1)?;
        assert_eq!(reference.sizes, vec![size; frames]);
        assert_eq!(reference.checksum(), expected);
        assert!(decode(ivf, 4, 2)? == reference);
    }
    Ok(())
}
