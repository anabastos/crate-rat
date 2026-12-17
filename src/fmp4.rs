//! Turns a fragmented MP4 (an init segment followed by `moof`+`mdat` fragments, which is what
//! concatenating SoundCloud's AAC HLS segments gives) into a plain, non-fragmented `.m4a`.
//! DJ software such as rekordbox refuses fragmented files, and this keeps the AAC audio as-is:
//! samples are copied, never re-encoded. Handles the single-audio-track files HLS produces.


struct Box<'a> {
    kind: [u8; 4],
    /// Offset of the box's first byte in the buffer it was read from.
    start: usize,
    /// The whole box, header included.
    raw: &'a [u8],
    /// The box's content, header excluded.
    body: &'a [u8],
}

fn read_boxes(data: &[u8], base: usize) -> Result<Vec<Box<'_>>, String> {
    let mut boxes = Vec::new();
    let mut offset = 0;
    while offset + 8 <= data.len() {
        let size32 = u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = data[offset + 4..offset + 8].try_into().unwrap();
        let (size, header) = match size32 {
            0 => (data.len() - offset, 8),
            1 => {
                if offset + 16 > data.len() {
                    return Err("truncated box header".into());
                }
                (u64::from_be_bytes(data[offset + 8..offset + 16].try_into().unwrap()) as usize, 16)
            }
            size => (size, 8),
        };
        if size < header || offset + size > data.len() {
            return Err(format!("truncated '{}' box", String::from_utf8_lossy(&kind)));
        }
        boxes.push(Box { kind, start: base + offset, raw: &data[offset..offset + size], body: &data[offset + header..offset + size] });
        offset += size;
    }
    Ok(boxes)
}

fn find<'a>(boxes: &'a [Box<'a>], kind: &[u8; 4]) -> Option<&'a Box<'a>> {
    boxes.iter().find(|candidate| &candidate.kind == kind)
}

fn child<'a>(parent: &Box<'a>, kind: &[u8; 4]) -> Result<Box<'a>, String> {
    let header = parent.raw.len() - parent.body.len();
    read_boxes(parent.body, parent.start + header)?
        .into_iter()
        .find(|candidate| &candidate.kind == kind)
        .ok_or_else(|| format!("missing '{}' box", String::from_utf8_lossy(kind)))
}

fn be_u32(bytes: &[u8], at: usize) -> Result<u32, String> {
    bytes.get(at..at + 4).map(|slice| u32::from_be_bytes(slice.try_into().unwrap())).ok_or_else(|| "truncated box".to_string())
}

fn be_u64(bytes: &[u8], at: usize) -> Result<u64, String> {
    bytes.get(at..at + 8).map(|slice| u64::from_be_bytes(slice.try_into().unwrap())).ok_or_else(|| "truncated box".to_string())
}

fn make_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&((body.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

fn full_box(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut content = vec![0, 0, 0, 0];
    content.extend_from_slice(body);
    make_box(kind, &content)
}

/// Copies a version-0/1 header box (`mvhd`, `tkhd`, `mdhd`) with its duration field set.
/// `duration_at_v0` / `duration_at_v1` are offsets into the body (after version+flags).
fn with_duration(original: &Box, duration_at_v0: usize, duration_at_v1: usize, duration: u64) -> Vec<u8> {
    let mut body = original.body.to_vec();
    if body.first() == Some(&1) {
        let at = 4 + duration_at_v1;
        if body.len() >= at + 8 {
            body[at..at + 8].copy_from_slice(&duration.to_be_bytes());
        }
    } else {
        let at = 4 + duration_at_v0;
        if body.len() >= at + 4 {
            body[at..at + 4].copy_from_slice(&(duration.min(u32::MAX as u64) as u32).to_be_bytes());
        }
    }
    make_box(&original.kind, &body)
}

fn timescale_of(header: &Box, at_v0: usize, at_v1: usize) -> Result<u32, String> {
    let at = if header.body.first() == Some(&1) { 4 + at_v1 } else { 4 + at_v0 };
    be_u32(header.body, at)
}

/// Returns `data` (an init segment plus fragments) as a non-fragmented MP4 file.
pub fn defragment(data: &[u8]) -> Result<Vec<u8>, String> {
    let top = read_boxes(data, 0)?;
    let moov = find(&top, b"moov").ok_or("not an MP4 stream (no 'moov' box)")?;
    let mvhd = child(moov, b"mvhd")?;
    let trak = child(moov, b"trak")?;
    let tkhd = child(&trak, b"tkhd")?;
    let track_id = be_u32(tkhd.body, if tkhd.body.first() == Some(&1) { 4 + 16 } else { 4 + 8 })?;
    let mdia = child(&trak, b"mdia")?;
    let mdhd = child(&mdia, b"mdhd")?;
    let hdlr = child(&mdia, b"hdlr")?;
    let minf = child(&mdia, b"minf")?;
    let stbl = child(&minf, b"stbl")?;
    let stsd = child(&stbl, b"stsd")?;

    // Per-track defaults from mvex/trex, used when a fragment doesn't override them.
    let (mut trex_duration, mut trex_size) = (0u32, 0u32);
    if let Ok(mvex) = child(moov, b"mvex") {
        let header = mvex.raw.len() - mvex.body.len();
        for trex in read_boxes(mvex.body, mvex.start + header)?.iter().filter(|candidate| &candidate.kind == b"trex") {
            if be_u32(trex.body, 4)? == track_id {
                trex_duration = be_u32(trex.body, 12)?;
                trex_size = be_u32(trex.body, 16)?;
            }
        }
    }

    let mut sizes: Vec<u32> = Vec::new();
    let mut durations: Vec<u32> = Vec::new();
    let mut samples: Vec<u8> = Vec::new();
    let mut fragment_count = 0;
    for moof in top.iter().filter(|candidate| &candidate.kind == b"moof") {
        fragment_count += 1;
        let header = moof.raw.len() - moof.body.len();
        for traf in read_boxes(moof.body, moof.start + header)?.iter().filter(|candidate| &candidate.kind == b"traf") {
            let tfhd = child(traf, b"tfhd")?;
            let tfhd_flags = be_u32(tfhd.body, 0)? & 0x00ff_ffff;
            if be_u32(tfhd.body, 4)? != track_id {
                continue;
            }
            let mut at = 8;
            let mut base_offset = moof.start as u64;
            if tfhd_flags & 0x01 != 0 {
                base_offset = be_u64(tfhd.body, at)?;
                at += 8;
            }
            if tfhd_flags & 0x02 != 0 {
                at += 4;
            }
            let mut default_duration = trex_duration;
            if tfhd_flags & 0x08 != 0 {
                default_duration = be_u32(tfhd.body, at)?;
                at += 4;
            }
            let mut default_size = trex_size;
            if tfhd_flags & 0x10 != 0 {
                default_size = be_u32(tfhd.body, at)?;
            }

            let traf_header = traf.raw.len() - traf.body.len();
            for trun in read_boxes(traf.body, traf.start + traf_header)?.iter().filter(|candidate| &candidate.kind == b"trun") {
                let flags = be_u32(trun.body, 0)? & 0x00ff_ffff;
                let count = be_u32(trun.body, 4)? as usize;
                let mut at = 8;
                let mut data_offset = base_offset as usize;
                if flags & 0x001 != 0 {
                    data_offset = (base_offset as i64 + be_u32(trun.body, at)? as i32 as i64) as usize;
                    at += 4;
                }
                if flags & 0x004 != 0 {
                    at += 4;
                }
                for _ in 0..count {
                    let mut duration = default_duration;
                    let mut size = default_size;
                    if flags & 0x100 != 0 {
                        duration = be_u32(trun.body, at)?;
                        at += 4;
                    }
                    if flags & 0x200 != 0 {
                        size = be_u32(trun.body, at)?;
                        at += 4;
                    }
                    if flags & 0x400 != 0 {
                        at += 4;
                    }
                    if flags & 0x800 != 0 {
                        at += 4;
                    }
                    let sample = data.get(data_offset..data_offset + size as usize).ok_or("fragment points past the end of the file")?;
                    samples.extend_from_slice(sample);
                    data_offset += size as usize;
                    sizes.push(size);
                    durations.push(duration);
                }
            }
        }
    }
    if fragment_count == 0 {
        return Err("MP4 stream has no fragments".into());
    }
    if sizes.is_empty() {
        return Err("MP4 stream has no audio samples".into());
    }

    let media_duration: u64 = durations.iter().map(|&duration| duration as u64).sum();
    let media_timescale = timescale_of(&mdhd, 8, 16)?.max(1);
    let movie_timescale = timescale_of(&mvhd, 8, 16)?.max(1);
    let movie_duration = media_duration * movie_timescale as u64 / media_timescale as u64;

    // Sample table: run-length durations, every sample size, and one chunk holding them all.
    let mut stts_runs: Vec<(u32, u32)> = Vec::new();
    for &duration in &durations {
        match stts_runs.last_mut() {
            Some((count, last)) if *last == duration => *count += 1,
            _ => stts_runs.push((1, duration)),
        }
    }
    let mut stts = (stts_runs.len() as u32).to_be_bytes().to_vec();
    for (count, duration) in &stts_runs {
        stts.extend_from_slice(&count.to_be_bytes());
        stts.extend_from_slice(&duration.to_be_bytes());
    }
    let mut stsz = 0u32.to_be_bytes().to_vec();
    stsz.extend_from_slice(&(sizes.len() as u32).to_be_bytes());
    for size in &sizes {
        stsz.extend_from_slice(&size.to_be_bytes());
    }
    let mut stsc = 1u32.to_be_bytes().to_vec();
    for value in [1u32, sizes.len() as u32, 1] {
        stsc.extend_from_slice(&value.to_be_bytes());
    }

    let build_moov = |chunk_offset: u32| -> Vec<u8> {
        let mut stco = 1u32.to_be_bytes().to_vec();
        stco.extend_from_slice(&chunk_offset.to_be_bytes());
        let stbl_body = [stsd.raw.to_vec(), full_box(b"stts", &stts), full_box(b"stsc", &stsc), full_box(b"stsz", &stsz), full_box(b"stco", &stco)].concat();
        let smhd = child(&minf, b"smhd").map(|found| found.raw.to_vec()).unwrap_or_else(|_| full_box(b"smhd", &[0, 0, 0, 0]));
        let dinf = child(&minf, b"dinf").map(|found| found.raw.to_vec()).unwrap_or_else(|_| {
            let url = full_box(b"url ", &[]);
            let mut dref = 1u32.to_be_bytes().to_vec();
            dref[3] = 1;
            dref.extend_from_slice(&url);
            // `url ` with flag 1 = "media is in this file".
            let mut dref_box = full_box(b"dref", &dref);
            let url_flags_at = dref_box.len() - url.len() + 11;
            dref_box[url_flags_at] = 1;
            make_box(b"dinf", &dref_box)
        });
        let minf_box = make_box(b"minf", &[smhd, dinf, make_box(b"stbl", &stbl_body)].concat());
        let mdia_box = make_box(b"mdia", &[with_duration(&mdhd, 12, 20, media_duration), hdlr.raw.to_vec(), minf_box].concat());
        let trak_box = make_box(b"trak", &[with_duration(&tkhd, 16, 24, movie_duration), mdia_box].concat());
        make_box(b"moov", &[with_duration(&mvhd, 12, 20, movie_duration), trak_box].concat())
    };

    let mut ftyp_body = b"M4A ".to_vec();
    ftyp_body.extend_from_slice(&0u32.to_be_bytes());
    ftyp_body.extend_from_slice(b"M4A mp42isom");
    let ftyp = make_box(b"ftyp", &ftyp_body);
    // moov goes before mdat ("fast start"); its size doesn't depend on the offset value.
    let moov_len = build_moov(0).len();
    let mdat_header = if samples.len() + 8 > u32::MAX as usize { 16 } else { 8 };
    let chunk_offset = u32::try_from(ftyp.len() + moov_len + mdat_header).map_err(|_| "file too large")?;

    let mut out = Vec::with_capacity(chunk_offset as usize + samples.len());
    out.extend_from_slice(&ftyp);
    out.extend_from_slice(&build_moov(chunk_offset));
    if mdat_header == 16 {
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(b"mdat");
        out.extend_from_slice(&((samples.len() + 16) as u64).to_be_bytes());
    } else {
        out.extend_from_slice(&((samples.len() + 8) as u32).to_be_bytes());
        out.extend_from_slice(b"mdat");
    }
    out.extend_from_slice(&samples);
    Ok(out)
}

/// Whether `data` looks like a fragmented MP4 (has `moof` boxes at the top level).
pub fn is_fragmented(data: &[u8]) -> bool {
    read_boxes(data, 0).map(|boxes| boxes.iter().any(|candidate| &candidate.kind == b"moof")).unwrap_or(false)
}


#[cfg(test)]
mod tests {
    use super::*;

    /// Five 6s AAC HLS segments (init + `.m4s`, as ffmpeg's `-hls_segment_type fmp4` writes
    /// them) concatenated, like SoundCloud's AAC streams once downloaded.
    #[test]
    fn defragments_concatenated_aac_hls() {
        let fragmented = include_bytes!("../tests/fixtures/aac_hls_fragmented.m4a");
        assert!(is_fragmented(fragmented));
        let plain = defragment(fragmented).unwrap();
        assert!(!is_fragmented(&plain));
        let kinds: Vec<[u8; 4]> = read_boxes(&plain, 0).unwrap().iter().map(|found| found.kind).collect();
        assert_eq!(kinds, vec![*b"ftyp", *b"moov", *b"mdat"]);
    }
}
