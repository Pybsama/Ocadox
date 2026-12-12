<?php

declare(strict_types=1);

namespace Lobe\Context;

use Lobe\Agent\Tools;

/**
 * A compact outline of the project: files plus the classes and functions in
 * them. Gives a small model the shape of the codebase without reading it all.
 *
 * Uses regular expressions per language, so it has no native dependencies.
 * A tree-sitter based version would be more precise and is a good upgrade.
 */
final class RepoMap
{
    private const PATTERNS = [
        'php' => '/^\s*(?:abstract\s+|final\s+|readonly\s+)*(?:class|interface|trait|enum)\s+(\w+)|^\s*(?:public|protected|private|static|\s)*function\s+(\w+)/m',
        'js|mjs|cjs|ts|tsx|jsx' => '/^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:class|function)\s+(\w+)|^\s*(?:export\s+)?const\s+(\w+)\s*=\s*(?:async\s*)?\(/m',
        'py' => '/^\s*(?:class|def|async def)\s+(\w+)/m',
        'rs' => '/^\s*(?:pub(?:\(\w+\))?\s+)?(?:fn|struct|enum|trait|impl)\s+(\w+)/m',
        'go' => '/^func\s+(?:\([^)]*\)\s*)?(\w+)|^type\s+(\w+)/m',
        'java|kt|cs' => '/^\s*(?:public|private|protected|static|final|abstract|\s)*(?:class|interface|enum|record)\s+(\w+)/m',
        'c|h|cpp|hpp|cc' => '/^(?:[\w\*\s]+?)\s+\**(\w+)\s*\([^;]*\)\s*\{/m',
        'lua' => '/^\s*(?:local\s+)?function\s+([\w\.:]+)/m',
        'rb' => '/^\s*(?:class|module|def)\s+([\w\.]+)/m',
    ];

    public static function build(string $root, int $maxChars = 6000): string
    {
        $files = Tools::projectFiles($root);
        $root = rtrim($root, '/') . '/';
        $lines = [];
        foreach ($files as $f) {
            $rel = substr($f, strlen($root));
            $ext = strtolower(pathinfo($f, PATHINFO_EXTENSION));
            $symbols = [];
            foreach (self::PATTERNS as $exts => $re) {
                if (in_array($ext, explode('|', $exts), true) && filesize($f) < 400_000) {
                    if (preg_match_all($re, (string) file_get_contents($f), $m, PREG_SET_ORDER)) {
                        foreach ($m as $hit) {
                            $name = $hit[2] ?? '' ?: $hit[1];
                            if ($name !== '' && !in_array($name, ['if', 'for', 'while', 'switch', 'return'], true)) {
                                $symbols[$name] = true;
                            }
                        }
                    }
                    break;
                }
            }
            $lines[] = $symbols ? $rel . ': ' . implode(', ', array_slice(array_keys($symbols), 0, 14)) : $rel;
        }
        $out = implode("\n", $lines);
        if (strlen($out) > $maxChars) {
            $out = substr($out, 0, $maxChars) . "\n… (" . count($files) . ' files total; use list_files and search for the rest)';
        }
        return $out;
    }
}
