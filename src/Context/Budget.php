<?php

declare(strict_types=1);

namespace Lobe\Context;

/**
 * Keeps a conversation inside a model's context window.
 *
 * Token counts are estimated (about 3.5 characters per token for code), which
 * is close enough to decide when to compact. When the history passes 70% of the
 * window, the middle turns are summarized by the fast lobe and replaced.
 */
final class Budget
{
    public const COMPACT_AT = 0.70;

    public static function tokens(array|string $x): int
    {
        if (is_string($x)) {
            return (int) ceil(strlen($x) / 3.5);
        }
        $n = 0;
        foreach ($x as $m) {
            $c = $m['content'] ?? '';
            $n += 4 + self::tokens(is_string($c) ? $c : json_encode($c));
        }
        return $n;
    }

    public static function needsCompaction(array $messages, int $ctx): bool
    {
        return self::tokens($messages) > $ctx * self::COMPACT_AT;
    }

    /**
     * Replace the middle of the conversation with a summary.
     * Keeps the system prompt, the first user message and the last 4 turns.
     * @param \Closure(string): string $summarize
     */
    public static function compact(array $messages, \Closure $summarize): array
    {
        if (count($messages) <= 7) {
            return $messages;
        }
        $head = array_slice($messages, 0, 2);
        $tail = array_slice($messages, -4);
        $middle = array_slice($messages, 2, -4);
        $text = '';
        foreach ($middle as $m) {
            $c = is_string($m['content']) ? $m['content'] : json_encode($m['content']);
            $text .= strtoupper($m['role']) . ': ' . substr($c, 0, 1500) . "\n";
        }
        $summary = $summarize($text);
        return [...$head, ['role' => 'user', 'content' => "Summary of earlier turns in this step:\n$summary"], ...$tail];
    }
}
