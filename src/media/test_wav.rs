use super::*;

pub(crate) fn wav(streaming: bool) -> Vec<u8> {
    let samples = 16000u32;
    let data = if streaming { 0xffffff00 } else { samples };
    let mut out = b"RIFF".to_vec();
    out.extend((data + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(8000u32.to_le_bytes());
    out.extend(16000u32.to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    out.resize(44 + samples as usize, 0);
    out
}

fn insert_chunk(mut bytes: Vec<u8>, id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut chunk = id.to_vec();
    chunk.extend((payload.len() as u32).to_le_bytes());
    chunk.extend(payload);
    if !payload.len().is_multiple_of(2) {
        chunk.push(0);
    }
    let riff = u32::from_le_bytes(bytes[4..8].try_into().unwrap()) + chunk.len() as u32;
    bytes[4..8].copy_from_slice(&riff.to_le_bytes());
    bytes.splice(36..36, chunk);
    bytes
}

pub(crate) fn tagged(streaming: bool) -> Vec<u8> {
    insert_chunk(wav(streaming), b"fshw", &[0x5a; 94])
}

#[test]
fn streamed_recording_preserves_metadata_and_accounts_for_chunk_padding() {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    let sample = |streaming| insert_chunk(tagged(streaming), b"JUNK", b"data!");
    let original = sample(true);
    file.write_all(&original).unwrap();
    let (mut reader, duration) = open_recording(file.path()).unwrap();
    assert_eq!(duration, Some(1.0));
    let mut uploaded = Vec::new();
    reader.read_to_end(&mut uploaded).unwrap();
    assert_eq!(uploaded, original);
    finish_infill_wav(file.as_file_mut()).unwrap();
    assert_eq!(std::fs::read(file.path()).unwrap(), sample(false));
    assert_eq!(open_recording(file.path()).unwrap().1, None);
}

#[test]
fn rejects_invalid_streams_without_rewriting_them() {
    let original = tagged(true);
    let mut cases = vec![
        original[..137].to_vec(),
        original[..146].to_vec(),
        original[..147].to_vec(),
        insert_chunk(original.clone(), b"data", &[0; 8]),
        insert_chunk(original.clone(), b"fmt ", &[0; 16]),
    ];
    for (offset, value) in [
        (4, 0xffffff24u32),
        (40, u32::MAX),
        (142, 0xffffffff),
        (24, 0),
        (32, 0),
        (20, 3),
    ] {
        let mut bytes = original.clone();
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        cases.push(bytes);
    }
    for data in cases {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&data).unwrap();
        assert!(open_recording(file.path()).is_err());
        assert!(finish_infill_wav(file.as_file_mut()).is_err());
        assert_eq!(std::fs::read(file.path()).unwrap(), data);
    }
}

#[test]
fn rejects_inconsistent_pcm_rates_and_frame_widths() {
    for (offset, value) in [(32, 1u16), (28, 1), (34, 0), (22, 2)] {
        let mut bytes = tagged(true);
        bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(&bytes).unwrap();
        assert!(open_recording(file.path()).is_err(), "offset {offset}");
        assert!(finish_infill_wav(file.as_file_mut()).is_err());
        assert_eq!(std::fs::read(file.path()).unwrap(), bytes);
    }
}
