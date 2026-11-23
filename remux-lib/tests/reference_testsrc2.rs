//! Reference-fixture tests against `testdata/essence/testsrc2.ubv`.
//!
//! - `demux_testsrc2_matches_reference_md5` runs the raw demux path (mp4=false)
//!   and asserts md5 hashes of the H.264 and AAC bitstreams. Output bytes are a
//!   pure rearrangement of the input UBV — no FFmpeg on the write path — so the
//!   hashes are platform-independent and stable across FFmpeg versions.
//! - `mp4_mux_testsrc2_produces_expected_stream` runs the default MP4-mux path
//!   (mp4=true) and opens the result with ffmpeg-next to verify codec,
//!   resolution, video frame count, timecode, and AAC packets. It also extracts and
//!   decodes a scaled JPEG thumbnail to exercise the decoder/scaler/encoder.
//!
//! `testdata/essence/testsrc2.ubv` is a synthetic fixture produced by
//! `create-ubv` from an `ffmpeg testsrc2` source (see `create-ubv/README.md`).

extern crate ffmpeg_next as ffmpeg;

use std::path::{Path, PathBuf};

use ffmpeg::codec::Id as CodecId;
use ffmpeg::media::Type;
use remux_lib::{ProgressEvent, RemuxConfig, process_file};

/// md5 of the Annex-B H.264 elementary stream demuxed from testsrc2.ubv.
const EXPECTED_H264_MD5: &str = "304044c46466cc7926a17ace81be9114";

/// md5 of the raw ADTS AAC elementary stream demuxed from testsrc2.ubv.
const EXPECTED_AAC_MD5: &str = "e2baa6d0f55ba3fd85f86fc3e8c591d6";

fn fixture_ubv() -> PathBuf {
    // remux-lib/ → workspace root → testdata/essence/
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../testdata/essence/testsrc2.ubv")
}

#[test]
fn demux_testsrc2_matches_reference_md5() {
    let ubv = fixture_ubv();
    assert!(ubv.exists(), "reference fixture missing: {}", ubv.display());

    let tmpdir = make_tmpdir();
    let config = RemuxConfig {
        // mp4=false selects the raw demux path: writes .h264 + .aac elementary
        // streams alongside each other instead of muxing into MP4.
        mp4: false,
        with_audio: true,
        with_video: true,
        output_folder: tmpdir.to_string_lossy().into_owned(),
        ..RemuxConfig::default()
    };

    let mut outputs: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let result = process_file(ubv.to_str().unwrap(), &config, &mut |ev| match ev {
        ProgressEvent::OutputGenerated { path } => outputs.push(path),
        ProgressEvent::PartitionError { error, .. } => errors.push(error),
        _ => {}
    })
    .expect("process_file returned an error");

    assert!(errors.is_empty(), "partition errors: {errors:?}");
    assert!(
        result.errors.is_empty(),
        "FileResult carried errors: {:?}",
        result.errors
    );

    let h264_path = outputs
        .iter()
        .find(|p| p.ends_with(".h264"))
        .unwrap_or_else(|| panic!("no .h264 output produced; outputs={outputs:?}"));
    let aac_path = outputs
        .iter()
        .find(|p| p.ends_with(".aac"))
        .unwrap_or_else(|| panic!("no .aac output produced; outputs={outputs:?}"));

    let h264_md5 = file_md5(h264_path);
    let aac_md5 = file_md5(aac_path);

    assert_eq!(
        h264_md5, EXPECTED_H264_MD5,
        "H.264 bitstream md5 mismatch (file: {h264_path})"
    );
    assert_eq!(
        aac_md5, EXPECTED_AAC_MD5,
        "AAC bitstream md5 mismatch (file: {aac_path})"
    );
}

fn file_md5(path: &str) -> String {
    let bytes = std::fs::read(path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    format!("{:x}", md5::compute(&bytes))
}

// Dimensions / frame count of the testsrc2 source (see
// scripts/create-test-ubv-round-trip.sh): 640x480 @ 30 fps for 5 s.
const EXPECTED_WIDTH: u32 = 640;
const EXPECTED_HEIGHT: u32 = 480;
const EXPECTED_VIDEO_FRAMES: usize = 150;

#[test]
fn mp4_mux_testsrc2_produces_expected_stream() {
    let ubv = fixture_ubv();
    assert!(ubv.exists(), "reference fixture missing: {}", ubv.display());

    let tmpdir = make_tmpdir();
    // mp4=true (the default) drives the FFmpeg MOV muxer — the path that would
    // break on FFmpeg ABI drift between minor versions.
    let config = RemuxConfig {
        output_folder: tmpdir.to_string_lossy().into_owned(),
        ..RemuxConfig::default()
    };

    let mut outputs: Vec<String> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    let result = process_file(ubv.to_str().unwrap(), &config, &mut |ev| match ev {
        ProgressEvent::OutputGenerated { path } => outputs.push(path),
        ProgressEvent::PartitionError { error, .. } => errors.push(error),
        _ => {}
    })
    .expect("process_file returned an error");

    assert!(errors.is_empty(), "partition errors: {errors:?}");
    assert!(
        result.errors.is_empty(),
        "FileResult carried errors: {:?}",
        result.errors
    );
    assert_eq!(
        outputs.len(),
        1,
        "expected exactly one MP4 output, got: {outputs:?}"
    );

    let output_path = Path::new(&outputs[0]);
    assert_eq!(
        output_path.file_name().unwrap(),
        "testsrc2_2024-01-01T00.00.00Z.mp4"
    );
    verify_mp4_output(output_path);

    // Test thumbnail creation
    let thumbnail = tmpdir.join("thumbnail.jpeg");
    remux_lib::thumbnail::extract_thumbnail(&outputs[0], thumbnail.to_str().unwrap(), 320)
        .expect("thumbnail extraction failed");

    let mut jpeg = ffmpeg::format::input(&thumbnail).expect("open generated JPEG");
    let stream = jpeg.streams().best(Type::Video).expect("JPEG video stream");
    assert_eq!(stream.parameters().id(), CodecId::MJPEG);
    let mut decoder = ffmpeg::codec::context::Context::from_parameters(stream.parameters())
        .expect("JPEG decoder context")
        .decoder()
        .video()
        .expect("JPEG decoder");
    let (_, packet) = jpeg.packets().next().expect("JPEG packet");
    decoder.send_packet(&packet).expect("send JPEG packet");
    let mut frame = ffmpeg::frame::Video::empty();
    decoder.receive_frame(&mut frame).expect("decode JPEG");
    assert_eq!((frame.width(), frame.height()), (320, 240));
}

/// Open the produced MP4 with ffmpeg-next and verify its streams and timecode.
fn verify_mp4_output(path: &Path) {
    ffmpeg::init().expect("ffmpeg init failed");
    let mut ictx = ffmpeg::format::input(&path)
        .unwrap_or_else(|e| panic!("open output {}: {e}", path.display()));

    let stream = ictx
        .streams()
        .best(Type::Video)
        .expect("output MP4 has no video stream");
    assert_eq!(stream.metadata().get("timecode"), Some("00:00:00:01"));
    let stream_index = stream.index();
    let params = stream.parameters();
    assert_eq!(
        params.id(),
        CodecId::H264,
        "expected H.264 output, got {:?}",
        params.id()
    );

    let (w, h) = unsafe {
        let raw = params.as_ptr();
        ((*raw).width as u32, (*raw).height as u32)
    };
    assert_eq!(w, EXPECTED_WIDTH, "width mismatch");
    assert_eq!(h, EXPECTED_HEIGHT, "height mismatch");

    let audio = ictx
        .streams()
        .best(Type::Audio)
        .expect("output MP4 has no audio");
    assert_eq!(audio.parameters().id(), CodecId::AAC);
    let audio_index = audio.index();

    // Packet count == frame count for non-fragmented H.264 in MP4.
    let mut packet_count = 0;
    let mut audio_packet_count = 0;
    for (stream, _) in ictx.packets() {
        if stream.index() == stream_index {
            packet_count += 1;
        } else if stream.index() == audio_index {
            audio_packet_count += 1;
        }
    }
    assert!(audio_packet_count > 0, "output AAC stream has no packets");
    assert_eq!(
        packet_count, EXPECTED_VIDEO_FRAMES,
        "video frame count mismatch: expected {EXPECTED_VIDEO_FRAMES}, got {packet_count}"
    );
}

fn make_tmpdir() -> PathBuf {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "remux-ref-testsrc2-{}-{}",
        std::process::id(),
        nanos
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
