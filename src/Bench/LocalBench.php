<?php

declare(strict_types=1);

namespace Lobe\Bench;

/**
 * Imports benchmark results into .lobe/scores.json so routing uses measured
 * skill instead of guesses.
 *
 * Accepted input (JSON or CSV), one row per model per category:
 *   [{"model": "qwen-coder-32b", "category": "coding", "score": 81.5, "tok_s": 38}, ...]
 *   model,category,score,tok_s
 *
 * Category names are mapped to Lobe skills (coding → code, reasoning → reason,
 * and so on). Scores between 0 and 1 are treated as fractions. If your
 * LocalBench export uses other field names, adjust FIELD_ALIASES below.
 */
final class LocalBench
{
    private const CATEGORY_MAP = [
        'code' => 'code', 'coding' => 'code', 'humaneval' => 'code', 'mbpp' => 'code', 'swe' => 'code', 'programming' => 'code',
        'reason' => 'reason', 'reasoning' => 'reason', 'math' => 'reason', 'logic' => 'reason', 'debug' => 'reason',
        'plan' => 'plan', 'planning' => 'plan', 'agentic' => 'plan', 'tool_use' => 'plan', 'tools' => 'plan', 'function_calling' => 'plan',
        'vision' => 'vision', 'vqa' => 'vision', 'image' => 'vision', 'multimodal' => 'vision',
        'fast' => 'fast', 'summary' => 'fast', 'summarization' => 'fast', 'writing' => 'fast', 'docs' => 'fast',
    ];

    private const FIELD_ALIASES = [
        'model' => ['model', 'model_id', 'name', 'model_name'],
        'category' => ['category', 'task', 'suite', 'benchmark', 'skill'],
        'score' => ['score', 'pass_rate', 'accuracy', 'pass@1', 'result'],
        'tok_s' => ['tok_s', 'tokens_per_second', 'tps', 'speed'],
    ];

    /** @return array{scores: array, unmapped: list<string>, rows: int} */
    public static function import(string $file, string $stateDir): array
    {
        $rows = self::read($file);
        $scoresFile = "$stateDir/scores.json";
        $scores = is_file($scoresFile) ? (json_decode((string) file_get_contents($scoresFile), true) ?: []) : [];
        $unmapped = [];
        $sums = [];
        foreach ($rows as $row) {
            $model = self::field($row, 'model');
            $cat = strtolower((string) self::field($row, 'category'));
            $score = self::field($row, 'score');
            if ($model === null || $score === null) {
                continue;
            }
            $tok = self::field($row, 'tok_s');
            if ($tok !== null) {
                $scores[$model]['tok_s'] = (float) $tok;
            }
            $skill = self::CATEGORY_MAP[$cat] ?? null;
            if ($skill === null) {
                foreach (self::CATEGORY_MAP as $k => $v) {
                    if ($cat !== '' && str_contains($cat, $k)) {
                        $skill = $v;
                        break;
                    }
                }
            }
            if ($skill === null) {
                $unmapped[$cat] = true;
                continue;
            }
            $s = (float) $score;
            $s = $s <= 1.0 ? $s * 100 : $s;
            $sums[$model][$skill][] = $s;
        }
        foreach ($sums as $model => $skills) {
            foreach ($skills as $skill => $vals) {
                $scores[$model]['skills'][$skill] = round(array_sum($vals) / count($vals), 1);
            }
        }
        file_put_contents($scoresFile, json_encode($scores, JSON_PRETTY_PRINT));
        return ['scores' => $scores, 'unmapped' => array_keys($unmapped), 'rows' => count($rows)];
    }

    private static function read(string $file): array
    {
        $raw = (string) file_get_contents($file);
        $j = json_decode($raw, true);
        if (is_array($j)) {
            $rows = $j['results'] ?? $j;
            // Also accept {"model": {"coding": 80, ...}} maps.
            if (!array_is_list($rows)) {
                $flat = [];
                foreach ($rows as $model => $cats) {
                    foreach ((array) $cats as $cat => $score) {
                        $flat[] = ['model' => $model, 'category' => $cat, 'score' => $score];
                    }
                }
                return $flat;
            }
            return $rows;
        }
        $lines = array_values(array_filter(array_map('trim', explode("\n", $raw))));
        $head = str_getcsv(array_shift($lines) ?? '', ',', '"', '');
        return array_map(static fn($l) => array_combine($head, array_pad(str_getcsv($l, ',', '"', ''), count($head), null)), $lines);
    }

    private static function field(array $row, string $name): mixed
    {
        foreach (self::FIELD_ALIASES[$name] as $k) {
            if (isset($row[$k]) && $row[$k] !== '') {
                return $row[$k];
            }
        }
        return null;
    }
}
