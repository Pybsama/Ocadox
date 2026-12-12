<?php

declare(strict_types=1);

namespace Lobe;

use Lobe\Hw\VramEstimator;

/**
 * Picks which model (and adapter) handles a step.
 *
 * Order of authority:
 *   1. Pins – "always use X for code" – beat everything.
 *   2. Mode "rules"   – a fixed skill → model table (falls through to scores if unset).
 *   3. Mode "scores"  – the highest skill score that fits the VRAM budget,
 *                       minus a small penalty for having to swap a model in.
 *   4. Mode "learned" – the skill score blended with how often that model's work
 *                       actually passed the checker for this kind of step.
 *
 * Every decision comes with a plain reason and the runner-up candidates, so the
 * UI can show why a lobe was picked.
 */
final class Router
{
    /** How many results it takes before history outweighs the benchmark score. */
    private const PRIOR_WEIGHT = 4;
    /** Points subtracted per second of expected load time. */
    private const SWAP_PENALTY = 1.5;

    public function __construct(private Config $cfg, private Scheduler $scheduler, private History $history) {}

    /** @return array{model: string, adapter: ?string, reason: string, candidates: list<array{model: string, score: float, note: string}>} */
    public function route(string $skill): array
    {
        $d = $this->cfg->data;
        if (!empty($d['pins'][$skill])) {
            return ['model' => $d['pins'][$skill], 'adapter' => null, 'reason' => "Pinned to $skill", 'candidates' => []];
        }
        if ($d['routing'] === 'rules' && !empty($d['rules'][$skill])) {
            return ['model' => $d['rules'][$skill], 'adapter' => null, 'reason' => "Rule for $skill", 'candidates' => []];
        }

        $cands = $this->candidates($skill);
        $label = $skill;
        foreach (['reason', 'code', 'fast'] as $fallback) {
            if ($cands !== []) {
                break;
            }
            // Nobody claims this skill (or nothing that claims it fits): use the next best kind.
            $cands = $fallback === $skill ? [] : $this->candidates($fallback);
            $label = "$skill (no $skill model fits; using best $fallback)";
        }
        if ($cands === []) {
            throw new \RuntimeException('No configured model fits the VRAM budget. Add models to lobe.config.json or raise the budget.');
        }
        usort($cands, static fn($a, $b) => $b['score'] <=> $a['score']);
        $top = $cands[0];
        $mode = $d['routing'] === 'learned' ? 'learned score' : 'skill score';
        return [
            'model' => $top['model'],
            'adapter' => $top['adapter'],
            'reason' => sprintf('Best %s for %s (%.0f)', $mode, $label, $top['score']),
            'candidates' => array_map(static fn($c) => ['model' => $c['model'] . ($c['adapter'] ? "+{$c['adapter']}" : ''), 'score' => round($c['score'], 1), 'note' => $c['note']], array_slice($cands, 0, 4)),
        ];
    }

    private function candidates(string $skill): array
    {
        $budget = $this->scheduler->budget();
        $out = [];
        foreach ($this->cfg->data['models'] as $m) {
            $fits = VramEstimator::estimate($m)['total'] <= $budget;
            $options = [[null, (float) ($m['skills'][$skill] ?? 0)]];
            foreach ($m['adapters'] ?? [] as $a) {
                $options[] = [$a['name'], (float) ($a['skills'][$skill] ?? 0)];
            }
            foreach ($options as [$adapter, $base]) {
                if ($base <= 0) {
                    continue;
                }
                if ($skill === 'vision' && empty($m['vision'])) {
                    continue;
                }
                if (!$fits) {
                    continue;
                }
                $score = $base;
                $note = 'benchmark';
                if ($this->cfg->data['routing'] === 'learned') {
                    $h = $this->history->get($m['id'], $skill);
                    $n = $h['pass'] + $h['fail'];
                    if ($n > 0) {
                        $p = (($base / 100) * self::PRIOR_WEIGHT + $h['pass']) / (self::PRIOR_WEIGHT + $n);
                        $score = $p * 100;
                        $note = "{$h['pass']}/{$n} passed";
                    }
                }
                $swap = $this->scheduler->swapCost($m['id']);
                $score -= $swap * self::SWAP_PENALTY;
                if ($swap > 0) {
                    $note .= ', needs loading';
                }
                $out[] = ['model' => $m['id'], 'adapter' => $adapter, 'score' => $score, 'note' => $note];
            }
        }
        return $out;
    }
}
