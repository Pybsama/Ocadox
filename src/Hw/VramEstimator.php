<?php

declare(strict_types=1);

namespace Lobe\Hw;

/**
 * "Will it fit?" – estimates VRAM for a model at a given context length.
 *
 *   weights  = file size, or params × bits ÷ 8
 *   KV cache = 2 (K and V) × layers × ctx × kv_heads × head_dim × kv_bits ÷ 8
 *   overhead = compute buffers and CUDA context, about 0.6 GB
 *
 * Without architecture facts the KV cache is estimated from the parameter
 * count, which is close for modern GQA models but not exact.
 */
final class VramEstimator
{
    public const OVERHEAD_GB = 0.6;

    /** @return array{weights: float, kv: float, overhead: float, total: float, exact: bool} */
    public static function estimate(array $model, ?int $ctx = null): array
    {
        $ctx ??= (int) ($model['ctx'] ?? 8192);
        $weights = isset($model['file_gb'])
            ? (float) $model['file_gb']
            : (float) ($model['params_b'] ?? 7) * (float) ($model['quant_bits'] ?? 4.5) / 8;
        $kvBits = (float) ($model['kv_bits'] ?? 16);

        $exact = isset($model['layers'], $model['kv_heads'], $model['head_dim']);
        if ($exact) {
            $kv = 2 * $model['layers'] * $ctx * $model['kv_heads'] * $model['head_dim'] * ($kvBits / 8) / 1e9;
        } else {
            // About 0.008 MB per token per billion params at f16 for GQA models.
            $kv = 0.008 * (float) ($model['params_b'] ?? max(1, $weights * 2)) * $ctx * ($kvBits / 16) / 1000;
        }
        foreach ($model['adapters'] ?? [] as $_) {
            $weights += 0.15;
        }
        $total = $weights + $kv + self::OVERHEAD_GB;
        return [
            'weights' => round($weights, 2),
            'kv' => round($kv, 2),
            'overhead' => self::OVERHEAD_GB,
            'total' => round($total, 2),
            'exact' => $exact,
        ];
    }

    /** The longest context that fits in $budgetGb, in steps of 1024 tokens. */
    public static function maxContext(array $model, float $budgetGb): int
    {
        $best = 0;
        for ($ctx = 1024; $ctx <= 262_144; $ctx += 1024) {
            if (self::estimate($model, $ctx)['total'] > $budgetGb) {
                break;
            }
            $best = $ctx;
        }
        return $best;
    }
}
