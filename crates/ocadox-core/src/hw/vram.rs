//! "Will it fit?" – VRAM for a model at a context length.
//!
//!   weights  = file size, or params × bits ÷ 8
//!   KV cache = 2 (K and V) × layers × ctx × kv_heads × head_dim × kv_bits ÷ 8
//!   overhead = compute buffers and CUDA context, about 0.6 GB
//!
//! Without architecture facts the KV cache is estimated from the parameter
//! count, which is close for modern GQA models but not exact.

use crate::config::ModelSpec;
use serde::Serialize;

pub const OVERHEAD_GB: f64 = 0.6;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Estimate {
    pub weights: f64,
    pub kv: f64,
    pub overhead: f64,
    pub total: f64,
    pub exact: bool,
}

fn r2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

pub fn estimate(m: &ModelSpec, ctx: Option<u64>) -> Estimate {
    let ctx = ctx.unwrap_or(m.ctx) as f64;
    let mut weights = m.file_gb.unwrap_or_else(|| m.params_b.unwrap_or(7.0) * m.quant_bits.unwrap_or(4.5) / 8.0);
    let kv_bits = m.kv_bits.unwrap_or(16.0);
    let exact = m.layers.is_some() && m.kv_heads.is_some() && m.head_dim.is_some();
    let kv = if exact {
        2.0 * m.layers.unwrap() as f64 * ctx * m.kv_heads.unwrap() as f64 * m.head_dim.unwrap() as f64 * (kv_bits / 8.0) / 1e9
    } else {
        // About 0.008 MB per token per billion params at f16 for GQA models.
        0.008 * m.params_b.unwrap_or((weights * 2.0).max(1.0)) * ctx * (kv_bits / 16.0) / 1000.0
    };
    weights += 0.15 * m.adapters.len() as f64;
    Estimate { weights: r2(weights), kv: r2(kv), overhead: OVERHEAD_GB, total: r2(weights + kv + OVERHEAD_GB), exact }
}

/// The longest context that fits in `budget_gb`, in steps of 1024 tokens.
pub fn max_context(m: &ModelSpec, budget_gb: f64) -> u64 {
    let mut best = 0;
    let mut ctx = 1024;
    while ctx <= 262_144 {
        if estimate(m, Some(ctx)).total > budget_gb {
            break;
        }
        best = ctx;
        ctx += 1024;
    }
    best
}
