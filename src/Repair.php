<?php

declare(strict_types=1);

namespace Lobe;

/**
 * Turns sloppy model output into usable JSON.
 *
 * Small local models often wrap JSON in prose or code fences, use single
 * quotes, leave trailing commas, write Python's True/None, or put the tool
 * call in a different shape. This fixes what it can; when it can't, the error
 * text is short and specific so it can go straight back to the model.
 */
final class Repair
{
    /** True when the last json() call had to fix the text (not just find it). */
    public static bool $lastRepaired = false;

    /** Parse the first JSON object in $text, repairing common mistakes. */
    public static function json(string $text): array
    {
        $text = preg_replace('~<think>.*?</think>~s', '', $text) ?? $text;
        $text = trim($text);
        self::$lastRepaired = false;

        $tries = [];
        $tries[] = $text;
        if (preg_match_all('~```(?:json)?\s*(.*?)```~s', $text, $m)) {
            array_push($tries, ...$m[1]);
        }
        if (preg_match('~<tool_call>(.*?)</tool_call>~s', $text, $m)) {
            $tries[] = $m[1];
        }
        $obj = self::firstObject($text);
        if ($obj !== null) {
            $tries[] = $obj;
        }

        foreach ($tries as $t) {
            $j = json_decode(trim($t), true);
            if (is_array($j)) {
                return $j;
            }
        }
        self::$lastRepaired = true;
        foreach ($tries as $t) {
            $fixed = self::fix(trim($t));
            $j = json_decode($fixed, true);
            if (is_array($j)) {
                return $j;
            }
            $inner = self::firstObject($fixed);
            if ($inner !== null && is_array($j = json_decode($inner, true))) {
                return $j;
            }
        }
        throw new \InvalidArgumentException($obj === null
            ? 'No JSON object found in the reply.'
            : 'The JSON in the reply could not be parsed: ' . json_last_error_msg() . '.');
    }

    /**
     * Normalize the many tool-call shapes models produce into {tool, args}.
     * @param array<string, array{required?: list<string>}> $tools tool name => spec
     * @return array{tool: string, args: array}
     */
    public static function toolCall(string $text, array $tools): array
    {
        $j = self::json($text);
        if (isset($j['tool_calls'][0])) {
            $j = $j['tool_calls'][0];
        }
        if (isset($j['function']) && is_array($j['function'])) {
            $j = $j['function'];
        }
        $name = $j['tool'] ?? $j['name'] ?? $j['action'] ?? null;
        $args = $j['args'] ?? $j['arguments'] ?? $j['parameters'] ?? $j['input'] ?? [];
        if (is_string($args)) {
            $args = json_decode($args, true) ?? self::json($args);
        }
        if (!is_string($name) || $name === '') {
            throw new \InvalidArgumentException('The reply has no "tool" field. Reply with {"tool": "<name>", "args": {...}}.');
        }
        if (!isset($tools[$name])) {
            $close = self::closest($name, array_keys($tools));
            if ($close !== null && levenshtein($name, $close) <= 3) {
                $name = $close;
            } else {
                throw new \InvalidArgumentException("There is no tool called \"$name\". Available: " . implode(', ', array_keys($tools)) . '.');
            }
        }
        if (!is_array($args)) {
            throw new \InvalidArgumentException('"args" must be an object.');
        }
        foreach ($tools[$name]['required'] ?? [] as $req) {
            if (!array_key_exists($req, $args)) {
                throw new \InvalidArgumentException("The $name tool needs \"$req\" in args.");
            }
        }
        return ['tool' => $name, 'args' => $args];
    }

    /** Find the first balanced {...} span, aware of strings. */
    public static function firstObject(string $s): ?string
    {
        $start = strpos($s, '{');
        if ($start === false) {
            return null;
        }
        $depth = 0;
        $quote = null;
        $len = strlen($s);
        for ($i = $start; $i < $len; $i++) {
            $c = $s[$i];
            if ($quote !== null) {
                if ($c === '\\') {
                    $i++;
                } elseif ($c === $quote) {
                    $quote = null;
                }
                continue;
            }
            if ($c === '"' || $c === "'") {
                $quote = $c;
            } elseif ($c === '{') {
                $depth++;
            } elseif ($c === '}') {
                $depth--;
                if ($depth === 0) {
                    return substr($s, $start, $i - $start + 1);
                }
            }
        }
        // Unclosed: the model stopped early. Close it and let fix() try.
        return substr($s, $start) . str_repeat('}', max(0, $depth));
    }

    public static function fix(string $s): string
    {
        $s = strtr($s, ["\u{201C}" => '"', "\u{201D}" => '"', "\u{2018}" => "'", "\u{2019}" => "'"]);
        $s = self::singleToDoubleQuotes($s);
        // Python and JS literals outside strings.
        $s = self::outsideStrings($s, static function (string $chunk): string {
            $chunk = preg_replace('/\bTrue\b/', 'true', $chunk) ?? $chunk;
            $chunk = preg_replace('/\bFalse\b/', 'false', $chunk) ?? $chunk;
            $chunk = preg_replace('/\b(None|undefined)\b/', 'null', $chunk) ?? $chunk;
            // Unquoted keys: {tool: "x"} -> {"tool": "x"}
            $chunk = preg_replace('/([{,]\s*)([A-Za-z_][A-Za-z0-9_]*)\s*:/', '$1"$2":', $chunk) ?? $chunk;
            // Trailing commas.
            return preg_replace('/,\s*([}\]])/', '$1', $chunk) ?? $chunk;
        });
        return $s;
    }

    /** Apply $fn only to the parts of a JSON-ish string that are outside "double-quoted" strings. */
    private static function outsideStrings(string $s, \Closure $fn): string
    {
        $parts = preg_split('/("(?:[^"\\\\]|\\\\.)*")/s', $s, -1, PREG_SPLIT_DELIM_CAPTURE) ?: [$s];
        $out = '';
        $buf = '';
        foreach ($parts as $i => $p) {
            if ($i % 2 === 1) {
                // Run $fn over accumulated non-string text with string placeholders kept intact.
                $out .= $fn($buf) . $p;
                $buf = '';
            } else {
                $buf .= $p;
            }
        }
        return $out . $fn($buf);
    }

    private static function singleToDoubleQuotes(string $s): string
    {
        $out = '';
        $len = strlen($s);
        $in = null;
        for ($i = 0; $i < $len; $i++) {
            $c = $s[$i];
            if ($in === null) {
                if ($c === '"' || $c === "'") {
                    $in = $c;
                    $out .= '"';
                    continue;
                }
                $out .= $c;
                continue;
            }
            if ($c === '\\' && $i + 1 < $len) {
                $next = $s[$i + 1];
                $out .= ($in === "'" && $next === "'") ? "'" : $c . $next;
                $i++;
                continue;
            }
            if ($c === $in) {
                $in = null;
                $out .= '"';
                continue;
            }
            $out .= ($c === '"' && $in === "'") ? '\\"' : $c;
        }
        return $out;
    }

    private static function closest(string $name, array $options): ?string
    {
        $best = null;
        $bestD = PHP_INT_MAX;
        foreach ($options as $o) {
            $d = levenshtein(strtolower($name), strtolower($o));
            if ($d < $bestD) {
                $bestD = $d;
                $best = $o;
            }
        }
        return $best;
    }
}
