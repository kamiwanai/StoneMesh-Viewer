//! Bounded decoding for Khronos EXT_meshopt_compression buffer views.
//! Keep the original JSON buffer/view indices so both static and rig paths
//! consume the same decoded accessors, including quantized attributes.
use gltf::json;
use meshoptimizer_rs::{codec, Workspace};
use std::{collections::BTreeMap, ops::Range};

const EXT: &str = "EXT_meshopt_compression";
const MAX_BUFFERS: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Attributes,
    Triangles,
    Indices,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    None,
    Oct,
    Quat,
    Exp,
}
#[derive(Debug)]
struct Job {
    source: usize,
    src: Range<usize>,
    dest: usize,
    dst: Range<usize>,
    count: usize,
    stride: usize,
    mode: Mode,
    filter: Filter,
}
#[derive(Debug)]
pub(super) struct Plan {
    jobs: Vec<Job>,
    fallback: Vec<bool>,
    scratch_bytes: usize,
}

fn error(s: &str) -> String {
    format!("EXT_meshopt_compression: {s}")
}
fn length(n: u64) -> Result<usize, String> {
    usize::try_from(n).map_err(|_| error("integer exceeds address space"))
}
fn range(offset: usize, size: usize, limit: usize) -> Result<Range<usize>, String> {
    let end = offset
        .checked_add(size)
        .ok_or_else(|| error("range overflow"))?;
    if size == 0 || end > limit {
        return Err(error("range exceeds buffer bounds"));
    }
    Ok(offset..end)
}

/// The extension's logical fallback buffer need not exist in the file.
/// Validate every reference before allocating any placeholder or invoking FFI.
pub(super) fn plan(
    root: &json::Root,
    has_bin: bool,
    cap: usize,
    mut check: impl FnMut() -> Result<(), String>,
) -> Result<Option<Plan>, String> {
    let tagged: Vec<_> = root
        .buffers
        .iter()
        .map(|b| {
            b.extensions
                .as_ref()
                .and_then(|e| e.others.get(EXT))
                .and_then(|v| v.get("fallback"))
                .and_then(|v| v.as_bool())
                == Some(true)
        })
        .collect();
    let any_views = root.buffer_views.iter().any(|v| {
        v.extensions
            .as_ref()
            .is_some_and(|e| e.others.contains_key(EXT))
    });
    if !any_views && !tagged.iter().any(|x| *x) {
        return Ok(None);
    }
    if root.buffers.len() > MAX_BUFFERS {
        return Err(error("too many buffers"));
    }
    let required = root.extensions_required.iter().any(|s| s == EXT);
    let sizes: Vec<_> = root
        .buffers
        .iter()
        .map(|b| length(b.byte_length.0))
        .collect::<Result<_, _>>()?;
    let mut fallback = tagged;
    // Untagged placeholder is also legal for a required extension, provided it
    // is not the actual GLB BIN buffer and all its views are compressed.
    for (i, b) in root.buffers.iter().enumerate() {
        if required && b.uri.is_none() && !(has_bin && i == 0) {
            fallback[i] = true;
        }
    }
    let mut jobs = Vec::new();
    let mut scratch_bytes = 0usize;
    let mut writes: BTreeMap<usize, Vec<Range<usize>>> = BTreeMap::new();
    for (i, v) in root.buffer_views.iter().enumerate() {
        if i % 256 == 0 {
            check()?;
        }
        let dest = v.buffer.value();
        let dest_size = *sizes
            .get(dest)
            .ok_or_else(|| error("invalid destination buffer"))?;
        let ext = v.extensions.as_ref().and_then(|e| e.others.get(EXT));
        let Some(ext) = ext else {
            if fallback[dest] {
                return Err(error("uncompressed view references placeholder"));
            }
            continue;
        };
        let obj = ext
            .as_object()
            .ok_or_else(|| error("invalid extension object"))?;
        let number = |name: &str| -> Result<usize, String> {
            length(
                obj.get(name)
                    .and_then(|v| v.as_u64())
                    .ok_or_else(|| error(&format!("invalid {name}")))?,
            )
        };
        let source = number("buffer")?;
        let source_size = *sizes
            .get(source)
            .ok_or_else(|| error("invalid compressed source buffer"))?;
        if fallback[source] {
            return Err(error("compressed data references fallback buffer"));
        }
        let src_offset = if obj.contains_key("byteOffset") {
            number("byteOffset")?
        } else {
            0
        };
        let src = range(src_offset, number("byteLength")?, source_size)?;
        let stride = number("byteStride")?;
        let count = number("count")?;
        let mode = match obj.get("mode").and_then(|v| v.as_str()) {
            Some("ATTRIBUTES") => Mode::Attributes,
            Some("TRIANGLES") => Mode::Triangles,
            Some("INDICES") => Mode::Indices,
            _ => return Err(error("invalid mode")),
        };
        let filter = match obj.get("filter") {
            None => Filter::None,
            Some(v) => match v.as_str() {
                Some("NONE") => Filter::None,
                Some("OCTAHEDRAL") => Filter::Oct,
                Some("QUATERNION") => Filter::Quat,
                Some("EXPONENTIAL") => Filter::Exp,
                _ => return Err(error("invalid filter")),
            },
        };
        if count == 0 || stride == 0 || v.byte_stride.is_some_and(|s| s.0 != stride) {
            return Err(error("invalid count or stride"));
        }
        match mode {
            Mode::Attributes if stride <= 256 && stride % 4 == 0 => {}
            Mode::Triangles
                if count % 3 == 0 && [2, 4].contains(&stride) && filter == Filter::None => {}
            Mode::Indices if [2, 4].contains(&stride) && filter == Filter::None => {}
            _ => return Err(error("invalid mode/stride/count/filter combination")),
        }
        match filter {
            Filter::Oct if ![4, 8].contains(&stride) => {
                return Err(error("invalid octahedral stride"))
            }
            Filter::Quat if stride != 8 => return Err(error("invalid quaternion stride")),
            _ => {}
        }
        let decoded = count
            .checked_mul(stride)
            .ok_or_else(|| error("decoded size overflow"))?;
        if decoded != length(v.byte_length.0)? {
            return Err(error("decoded size differs from byteLength"));
        }
        let dst = range(
            length(v.byte_offset.map_or(0, |x| x.0))?,
            decoded,
            dest_size,
        )?;
        let scratch = decoded
            .checked_add(3)
            .ok_or_else(|| error("scratch overflow"))?
            & !3;
        scratch_bytes = scratch_bytes.max(scratch);
        writes.entry(dest).or_default().push(dst.clone());
        jobs.push(Job {
            source,
            src,
            dest,
            dst,
            count,
            stride,
            mode,
            filter,
        });
    }
    // A logical placeholder must actually be used; optional unbacked placeholders
    // are invalid. Real fallback data (URI or BIN) can be skipped when tagged.
    for (i, is_fallback) in fallback.iter().enumerate() {
        if *is_fallback
            && (!writes.contains_key(&i)
                || (!required && root.buffers[i].uri.is_none() && !(has_bin && i == 0)))
        {
            return Err(error("invalid or unused fallback buffer"));
        }
    }
    for ranges in writes.values_mut() {
        ranges.sort_unstable_by_key(|r| r.start);
        if ranges.windows(2).any(|p| p[0].end > p[1].start) {
            return Err(error("overlapping decoded views"));
        }
    }
    // Never overwrite compressed bytes while later views may still need them.
    for j in &jobs {
        if let Some(rs) = writes.get(&j.source) {
            let k = rs.partition_point(|r| r.end <= j.src.start);
            if rs.get(k).is_some_and(|r| r.start < j.src.end) {
                return Err(error("compressed bytes overlap decode destination"));
            }
        }
    }
    let total = sizes
        .iter()
        .try_fold(scratch_bytes, |sum, n| sum.checked_add(*n))
        .ok_or_else(|| error("total size overflow"))?;
    if total > cap {
        return Err(error("total decoded data limit exceeded"));
    }
    Ok(Some(Plan {
        jobs,
        fallback,
        scratch_bytes,
    }))
}

impl Plan {
    pub(super) fn scratch_bytes(&self) -> usize {
        self.scratch_bytes
    }
    pub(super) fn is_fallback(&self, i: usize) -> bool {
        self.fallback[i]
    }
    pub(super) fn allocate_fallback(
        &self,
        len: usize,
        remaining: usize,
    ) -> Result<(Vec<u8>, usize), String> {
        if len > remaining {
            return Err(error("total decoded data limit exceeded"));
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| error("out of memory"))?;
        bytes.resize(len, 0);
        Ok((bytes, len))
    }
    pub(super) fn decode(
        &self,
        buffers: &mut [Result<Vec<u8>, String>],
        mut check: impl FnMut() -> Result<(), String>,
    ) -> Result<(), String> {
        // A reusable byte scratch buffer keeps the same bounded memory budget.
        // The scalar Rust decoder takes checked byte slices and does not allocate.
        let mut scratch: Vec<u8> = Vec::new();
        scratch
            .try_reserve_exact(self.scratch_bytes)
            .map_err(|_| error("out of memory"))?;
        scratch.resize(self.scratch_bytes, 0);
        let mut workspace = Workspace::default();
        for j in &self.jobs {
            check()?;
            let src = buffers
                .get(j.source)
                .ok_or_else(|| error("missing compressed buffer"))?
                .as_ref()
                .map_err(Clone::clone)?
                .get(j.src.clone())
                .ok_or_else(|| error("truncated compressed data"))?;
            let decoded = &mut scratch[..j.dst.len()];
            // Raw methods support both v0 and v1 streams (including the version
            // emitted by the official encoder). Parent EXT metadata was validated
            // by plan(), so decode the corresponding postfilter separately.
            match j.mode {
                Mode::Attributes => codec::decode_vertex_buffer_into(
                    decoded,
                    j.count,
                    j.stride,
                    src,
                    &mut workspace,
                ),
                Mode::Triangles => {
                    codec::decode_index_buffer_into(decoded, j.count, j.stride, src, &mut workspace)
                }
                Mode::Indices => codec::decode_index_sequence_into(
                    decoded,
                    j.count,
                    j.stride,
                    src,
                    &mut workspace,
                ),
            }
            .map_err(|_| error("invalid compressed bitstream"))?;
            match j.filter {
                Filter::None => Ok(()),
                Filter::Oct => codec::decode_filter_oct(decoded, j.count, j.stride, &mut workspace),
                Filter::Quat => {
                    codec::decode_filter_quat(decoded, j.count, j.stride, &mut workspace)
                }
                Filter::Exp => codec::decode_filter_exp(decoded, j.count, j.stride, &mut workspace),
            }
            .map_err(|_| error("invalid compressed filter values"))?;
            check()?;
            let dst = buffers
                .get_mut(j.dest)
                .ok_or_else(|| error("missing decoded buffer"))?
                .as_mut()
                .map_err(|e| e.clone())?
                .get_mut(j.dst.clone())
                .ok_or_else(|| error("truncated decoded destination"))?;
            dst.copy_from_slice(decoded);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn root(s: &str) -> json::Root {
        gltf::Gltf::from_slice_without_validation(s.as_bytes())
            .unwrap()
            .document
            .into_json()
    }
    fn fixture(
        src_len: usize,
        count: usize,
        stride: usize,
        mode: &str,
        filter: &str,
        tag: bool,
    ) -> json::Root {
        let len = count.saturating_mul(stride);
        let fallback = if tag {
            r#", "extensions":{"EXT_meshopt_compression":{"fallback":true}}"#
        } else {
            ""
        };
        root(&format!(
            r#"{{"asset":{{"version":"2.0"}},"extensionsUsed":["{EXT}"],"extensionsRequired":["{EXT}"],"buffers":[{{"byteLength":{src_len}}},{{"byteLength":{len}{fallback}}}],"bufferViews":[{{"buffer":1,"byteLength":{len},"extensions":{{"{EXT}":{{"buffer":0,"byteLength":{src_len},"byteStride":{stride},"count":{count},"mode":"{mode}","filter":"{filter}"}}}}}}]}}"#
        ))
    }
    fn decode(r: &json::Root, encoded: Vec<u8>) -> Result<Vec<u8>, String> {
        let p = plan(r, true, 4096, || Ok(()))?.unwrap();
        let mut b = vec![
            Ok(encoded),
            Ok(
                p.allocate_fallback(r.buffers[1].byte_length.0 as usize, 4096)?
                    .0,
            ),
        ];
        p.decode(&mut b, || Ok(()))?;
        b.pop().unwrap()
    }
    // Independent fixtures generated by the official meshoptimizer C++ encoder
    // (meshopt 0.7.0), not the Rust decoder under test.
    const VERTICES: &[u8] = &[
        161, 255, 0, 237, 12, 47, 210, 0, 171, 0, 131, 132, 0, 103, 0, 165, 166, 0, 35, 0, 67, 68,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 120, 86, 52, 18, 0,
    ];
    const TRIANGLES: &[u8] = &[
        225, 240, 16, 0, 118, 135, 86, 103, 120, 169, 134, 101, 137, 104, 152, 1, 105, 0, 0,
    ];
    const INDICES: &[u8] = &[209, 0, 4, 4, 0, 2, 8, 0, 0, 0, 0];
    const OCT: &[u8] = &[
        161, 170, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 127, 127, 0,
    ];
    const QUAT: &[u8] = &[
        161, 170, 170, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 127, 0, 0,
    ];
    const EXP: &[u8] = &[
        161, 170, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0,
    ];
    #[test]
    fn tagged_and_untagged_attributes() {
        let input = [0x1234_5678u32, 1, 7, 0xdead_beef, 88];
        let encoded = VERTICES.to_vec();
        let bytes: Vec<_> = input.iter().flat_map(|x| x.to_le_bytes()).collect();
        for tagged in [false, true] {
            let r = fixture(encoded.len(), input.len(), 4, "ATTRIBUTES", "NONE", tagged);
            assert_eq!(decode(&r, encoded.clone()).unwrap(), bytes);
        }
    }
    #[test]
    fn triangle_and_index_sequence_in_both_widths() {
        let input = [0u32, 1, 2, 2, 1, 3];
        for (tri, mode) in [(true, "TRIANGLES"), (false, "INDICES")] {
            let encoded = if tri { TRIANGLES } else { INDICES }.to_vec();
            for stride in [2, 4] {
                let r = fixture(encoded.len(), input.len(), stride, mode, "NONE", true);
                let decoded = decode(&r, encoded.clone()).unwrap();
                // The triangle codec can rotate corners cyclically.
                let mut out: Vec<u32> = if stride == 2 {
                    decoded
                        .chunks_exact(2)
                        .map(|p| u16::from_le_bytes(p.try_into().unwrap()) as u32)
                        .collect()
                } else {
                    decoded
                        .chunks_exact(4)
                        .map(|p| u32::from_le_bytes(p.try_into().unwrap()))
                        .collect()
                };
                if tri {
                    for t in out.chunks_exact_mut(3) {
                        let i = t.iter().enumerate().min_by_key(|(_, n)| *n).unwrap().0;
                        t.rotate_left(i);
                    }
                }
                assert_eq!(out, if tri { [0, 1, 2, 1, 3, 2] } else { input });
            }
        }
    }
    #[test]
    fn post_filters_restore_known_values() {
        for (filter, stride, encoded) in [
            ("OCTAHEDRAL", 4usize, OCT),
            ("QUATERNION", 8usize, QUAT),
            ("EXPONENTIAL", 4usize, EXP),
        ] {
            let enc = encoded.to_vec();
            let decoded = decode(
                &fixture(enc.len(), 1, stride, "ATTRIBUTES", filter, true),
                enc,
            )
            .unwrap();
            match filter {
                "OCTAHEDRAL" => assert_eq!(decoded, [0, 0, 127, 127]),
                "QUATERNION" => {
                    let q: Vec<_> = decoded
                        .chunks_exact(2)
                        .map(|p| i16::from_le_bytes(p.try_into().unwrap()))
                        .collect();
                    assert_eq!(q, [0, 0, 0, 32767]);
                }
                _ => assert_eq!(decoded, 3f32.to_le_bytes()),
            }
        }
    }
    #[test]
    fn validates_before_decode() {
        let enc = vec![
            161, 171, 0, 2, 2, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0,
            0, 0,
        ];
        for (stride, mode, filter) in [
            (0, "ATTRIBUTES", "NONE"),
            (3, "ATTRIBUTES", "NONE"),
            (260, "ATTRIBUTES", "NONE"),
            (4, "TRIANGLES", "NONE"),
            (4, "INDICES", "OCTAHEDRAL"),
            (4, "ATTRIBUTES", "QUATERNION"),
            (4, "ATTRIBUTES", "UNKNOWN"),
        ] {
            let r = fixture(enc.len(), 4, stride, mode, filter, true);
            assert!(plan(&r, true, 4096, || Ok(())).is_err());
        }
        let r = fixture(enc.len(), 4, 4, "ATTRIBUTES", "NONE", true);
        assert!(plan(&r, true, enc.len() + 16, || Ok(())).is_err()); // scratch included
        assert!(plan(&r, true, 4096, || Err("cancelled".into())).is_err());
        assert!(decode(&r, vec![0; enc.len()]).is_err());
        assert!(decode(&r, enc[..enc.len() - 1].to_vec()).is_err());
        let mut wrong = r.clone();
        wrong.buffer_views[0].byte_length.0 = 15;
        assert!(plan(&wrong, true, 4096, || Ok(())).is_err());
        let mut overlap = r.clone();
        overlap.buffer_views.push(overlap.buffer_views[0].clone());
        assert!(plan(&overlap, true, 4096, || Ok(())).is_err());
        let mut uncompressed = r.clone();
        let mut view = uncompressed.buffer_views[0].clone();
        view.extensions = None;
        uncompressed.buffer_views.push(view);
        assert!(plan(&uncompressed, true, 4096, || Ok(())).is_err());
        let mut source = r.clone();
        source.buffers[0].extensions = source.buffers[1].extensions.clone();
        assert!(plan(&source, true, 4096, || Ok(())).is_err());
    }
}
