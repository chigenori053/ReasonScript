//! `.rstensor` file encode/decode, matching `frontend/tensor/runtime.py`'s
//! `_encode_tensor_file` / `_decode_tensor_file` / `_pack_tensor_data` /
//! `_unpack_tensor_data` byte-for-byte: magic `RSNTNSR1`, a little-endian
//! `u32` header length, a JSON header, then the packed body. The header
//! is read generically (any valid JSON with the right keys), so this
//! doesn't need to reproduce Python's exact `json.dumps` formatting to
//! round-trip with it -- see `_decode_tensor_file` on the Python side,
//! which does `json.loads(...)`, not a byte comparison.

use sha2::{Digest, Sha256};

use crate::dtype::Dtype;
use crate::error::{Result, TensorCoreError};

use crate::store::TensorData;

const MAGIC: &[u8; 8] = b"RSNTNSR1";
pub const PROFILE: &str = "reasonscript-tensor-file/1.0";

pub const HALF_PROFILE: &str = "reasonscript-tensor-file/f16-1.0";

pub fn encode_half(tensor: &TensorData) -> Result<(Vec<u8>, String)> {
    if tensor.dtype != Dtype::F32 {
        return Err(TensorCoreError::new("TSF-002", "FP16 storage expects f32"));
    }
    let mut bytes = Vec::with_capacity(tensor.data.len() * 2);
    for &v in &tensor.data {
        let x = half::f16::from_f32(v as f32);
        if !x.is_finite() {
            return Err(TensorCoreError::new(
                "TSF-010",
                "Tensor value outside FP16 range",
            ));
        }
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    Ok(encode_body(tensor, bytes, HALF_PROFILE, "f16"))
}

pub fn encode(tensor: &TensorData) -> (Vec<u8>, String) {
    encode_body(tensor, pack(tensor), PROFILE, tensor.dtype.name())
}
fn encode_body(
    tensor: &TensorData,
    body: Vec<u8>,
    profile: &str,
    dtype: &str,
) -> (Vec<u8>, String) {
    let digest = Sha256::digest(&body);
    let checksum = hex(&digest);
    let header = serde_json::json!({
        "byte_size": body.len(),
        "dtype": dtype,
        "payload_sha256": checksum,
        "profile": profile,
        "shape": tensor.shape,
    });
    let header_bytes = serde_json::to_vec(&header).expect("header always serializes");
    let mut payload = Vec::with_capacity(8 + 4 + header_bytes.len() + body.len());
    payload.extend_from_slice(MAGIC);
    payload.extend_from_slice(&(header_bytes.len() as u32).to_le_bytes());
    payload.extend_from_slice(&header_bytes);
    payload.extend_from_slice(&body);
    (payload, checksum)
}

pub fn decode(payload: &[u8]) -> Result<TensorData> {
    decode_verified(payload).map(|(t, _)| t)
}

/// Return the verified payload identity alongside the decoded tensor.
pub(crate) fn decode_verified(payload: &[u8]) -> Result<(TensorData, [u8; 32])> {
    if payload.len() < 12 || &payload[..8] != MAGIC {
        return Err(TensorCoreError::new("TIO-003", "invalid Tensor file magic"));
    }
    let header_size = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
    if header_size > payload.len().saturating_sub(12) {
        return Err(TensorCoreError::new(
            "TIO-003",
            "invalid Tensor file header",
        ));
    }
    let header: serde_json::Value = serde_json::from_slice(&payload[12..12 + header_size])
        .map_err(|_| TensorCoreError::new("TIO-003", "invalid Tensor file header"))?;
    let body = &payload[12 + header_size..];

    let profile = header.get("profile").and_then(|v| v.as_str());
    let byte_size = header.get("byte_size").and_then(|v| v.as_u64());
    let payload_sha256 = header.get("payload_sha256").and_then(|v| v.as_str());
    let checksum = Sha256::digest(body);
    let digest = hex(&checksum);
    let half = profile == Some(HALF_PROFILE);
    if (!half && profile != Some(PROFILE))
        || byte_size != Some(body.len() as u64)
        || payload_sha256 != Some(digest.as_str())
    {
        return Err(TensorCoreError::new(
            "TIO-004",
            "Tensor file checksum or size mismatch",
        ));
    }

    let dtype_name = header
        .get("dtype")
        .and_then(|v| v.as_str())
        .ok_or_else(|| TensorCoreError::new("TSF-002", "missing dtype in Tensor file header"))?;
    let dtype = if half {
        if dtype_name != "f16" || !body.len().is_multiple_of(2) {
            return Err(TensorCoreError::new("TIO-003", "invalid FP16 payload"));
        }
        Dtype::F32
    } else {
        Dtype::parse(dtype_name)?
    };
    let shape: Vec<usize> = header
        .get("shape")
        .and_then(|v| v.as_array())
        .ok_or_else(|| TensorCoreError::new("TSF-003", "missing shape in Tensor file header"))?
        .iter()
        .map(|v| usize::try_from(v.as_u64()?).ok())
        .collect::<Option<_>>()
        .ok_or_else(|| TensorCoreError::new("TSF-003", "invalid Tensor dimension"))?;

    let data = if half {
        body.chunks_exact(2)
            .map(|b| half::f16::from_le_bytes([b[0], b[1]]).to_f64())
            .collect()
    } else {
        unpack(dtype, body)?
    };
    if shape.iter().try_fold(1usize, |n, &d| n.checked_mul(d)) != Some(data.len()) {
        return Err(TensorCoreError::new(
            "TSF-003",
            "Tensor file shape mismatch",
        ));
    }
    Ok((TensorData { shape, dtype, data }, checksum.into()))
}

fn pack(tensor: &TensorData) -> Vec<u8> {
    let width = tensor.dtype.byte_width();
    let mut body = Vec::with_capacity(tensor.data.len() * width);
    for &value in &tensor.data {
        match tensor.dtype {
            Dtype::Bool => body.push(if value != 0.0 { 1 } else { 0 }),
            Dtype::I32 => body.extend_from_slice(&(value as i32).to_le_bytes()),
            Dtype::I64 => body.extend_from_slice(&(value as i64).to_le_bytes()),
            Dtype::F32 => body.extend_from_slice(&(value as f32).to_le_bytes()),
            Dtype::F64 => body.extend_from_slice(&value.to_le_bytes()),
        }
    }
    body
}

fn unpack(dtype: Dtype, body: &[u8]) -> Result<Vec<f64>> {
    let width = dtype.byte_width();
    if width == 0 || !body.len().is_multiple_of(width) {
        return Err(TensorCoreError::new(
            "TIO-003",
            "Tensor payload alignment is invalid",
        ));
    }
    let mut data = Vec::with_capacity(body.len() / width);
    for chunk in body.chunks_exact(width) {
        let value = match dtype {
            Dtype::Bool => (chunk[0] != 0) as u8 as f64,
            Dtype::I32 => i32::from_le_bytes(chunk.try_into().unwrap()) as f64,
            Dtype::I64 => i64::from_le_bytes(chunk.try_into().unwrap()) as f64,
            Dtype::F32 => f32::from_le_bytes(chunk.try_into().unwrap()) as f64,
            Dtype::F64 => f64::from_le_bytes(chunk.try_into().unwrap()),
        };
        data.push(value);
    }
    Ok(data)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[cfg(test)]
mod half_tests {
    use super::*;
    #[test]
    fn fp16_file_roundtrip_range_and_checksum() {
        let mut t = TensorData {
            shape: vec![3],
            dtype: Dtype::F32,
            data: vec![-2., 1.0001, 65504.],
        };
        let (mut payload, _) = encode_half(&t).unwrap();
        let n = u32::from_le_bytes(payload[8..12].try_into().unwrap()) as usize;
        assert_eq!(payload.len(), 12 + n + 6);
        let result = decode(&payload).unwrap();
        assert_eq!(result.dtype, Dtype::F32);
        assert_eq!(result.data, [-2., 1., 65504.]);
        *payload.last_mut().unwrap() ^= 1;
        assert!(decode(&payload).is_err());
        t.data[0] = 70000.;
        assert!(encode_half(&t).is_err());
    }
}
