<?php

declare(strict_types=1);

namespace Lobe\Agent;

use Lobe\Mcp\McpClient;
use Lobe\Proc;
use Lobe\Sandbox;

/**
 * The tools a specialist can call. Every call is one JSON object:
 *   {"tool": "<name>", "args": {...}}
 */
final class Tools
{
    private const MAX_RESULT = 6000;

    /** @var list<McpClient> */
    private array $mcp;

    public function __construct(private Sandbox $sandbox, private Board $board, array $mcp = [])
    {
        $this->mcp = $mcp;
    }

    /** @return array<string, array{description: string, args: string, required: list<string>}> */
    public function specs(): array
    {
        $specs = [
            'list_files' => ['description' => 'List files under a folder (recursive, ignores .git and build folders).', 'args' => '{"path": "."}', 'required' => []],
            'read_file' => ['description' => 'Read a file. Optional 1-based line range.', 'args' => '{"path": "src/a.php", "start": 1, "end": 120}', 'required' => ['path']],
            'search' => ['description' => 'Search file contents with a regular expression.', 'args' => '{"pattern": "function login", "path": "."}', 'required' => ['pattern']],
            'write_file' => ['description' => 'Create or overwrite a whole file.', 'args' => '{"path": "src/new.php", "content": "..."}', 'required' => ['path', 'content']],
            'edit_file' => ['description' => 'Replace one exact snippet in a file. "find" must match exactly once.', 'args' => '{"path": "src/a.php", "find": "old text", "replace": "new text"}', 'required' => ['path', 'find', 'replace']],
            'run_command' => ['description' => 'Run a shell command in the project (sandboxed, may need approval).', 'args' => '{"command": "composer test"}', 'required' => ['command']],
            'note' => ['description' => 'Leave a note on the shared task board for later steps.', 'args' => '{"text": "Auth lives in src/Auth.php"}', 'required' => ['text']],
            'finish' => ['description' => 'End this step with a one or two sentence summary of what you did.', 'args' => '{"summary": "..."}', 'required' => ['summary']],
        ];
        foreach ($this->mcp as $client) {
            foreach ($client->tools as $t) {
                $specs[$client->name . '.' . $t['name']] = [
                    'description' => $t['description'] ?? '',
                    'args' => json_encode($t['inputSchema']['properties'] ?? new \stdClass()),
                    'required' => $t['inputSchema']['required'] ?? [],
                ];
            }
        }
        return $specs;
    }

    public function describe(): string
    {
        $out = '';
        foreach ($this->specs() as $name => $s) {
            $out .= "- $name: {$s['description']} args: {$s['args']}\n";
        }
        return $out;
    }

    /** @return array{ok: bool, result: string} */
    public function call(string $tool, array $args): array
    {
        try {
            $result = match ($tool) {
                'list_files' => $this->listFiles((string) ($args['path'] ?? '.')),
                'read_file' => $this->readFile((string) $args['path'], (int) ($args['start'] ?? 1), isset($args['end']) ? (int) $args['end'] : null),
                'search' => $this->search((string) $args['pattern'], (string) ($args['path'] ?? '.')),
                'write_file' => $this->writeFile((string) $args['path'], (string) $args['content']),
                'edit_file' => $this->editFile((string) $args['path'], (string) $args['find'], (string) $args['replace']),
                'run_command' => $this->runCommand((string) $args['command']),
                'note' => $this->board->note((string) $args['text']),
                'finish' => 'ok',
                default => $this->callMcp($tool, $args),
            };
            return ['ok' => true, 'result' => self::clip($result)];
        } catch (\Throwable $e) {
            return ['ok' => false, 'result' => $e->getMessage()];
        }
    }

    private function path(string $rel): string
    {
        $root = rtrim($this->sandbox->root, '/');
        $rel = ltrim(str_replace('\\', '/', $rel), '/');
        $parts = [];
        foreach (explode('/', $rel) as $p) {
            if ($p === '' || $p === '.') {
                continue;
            }
            if ($p === '..') {
                if ($parts === []) {
                    throw new \InvalidArgumentException("\"$rel\" points outside the project.");
                }
                array_pop($parts);
                continue;
            }
            $parts[] = $p;
        }
        if (($parts[0] ?? '') === '.git') {
            throw new \InvalidArgumentException('The .git folder is off limits.');
        }
        return $parts === [] ? $root : $root . '/' . implode('/', $parts);
    }

    private function listFiles(string $rel): string
    {
        $files = self::projectFiles($this->path($rel));
        $root = rtrim($this->sandbox->root, '/') . '/';
        $list = array_map(static fn($f) => substr($f, strlen($root)), $files);
        return count($list) > 400
            ? implode("\n", array_slice($list, 0, 400)) . "\n… and " . (count($list) - 400) . ' more'
            : (implode("\n", $list) ?: '(empty)');
    }

    /** @return list<string> absolute paths */
    public static function projectFiles(string $dir): array
    {
        if (Proc::which('rg')) {
            $r = Proc::run(['rg', '--files', '--hidden', '-g', '!.git', '-g', '!.lobe', $dir], null, 20);
            if ($r['code'] === 0 || $r['code'] === 1) {
                $out = array_values(array_filter(explode("\n", $r['out'])));
                sort($out);
                return $out;
            }
        }
        $skip = ['.git', '.lobe', 'node_modules', 'vendor', 'dist', 'build', 'target', '.venv', '__pycache__'];
        $out = [];
        $it = new \RecursiveIteratorIterator(new \RecursiveCallbackFilterIterator(
            new \RecursiveDirectoryIterator($dir, \FilesystemIterator::SKIP_DOTS),
            static fn(\SplFileInfo $f) => !($f->isDir() && in_array($f->getFilename(), $skip, true)),
        ));
        foreach ($it as $f) {
            $out[] = $f->getPathname();
        }
        sort($out);
        return $out;
    }

    private function readFile(string $rel, int $start, ?int $end): string
    {
        $p = $this->path($rel);
        if (!is_file($p)) {
            throw new \InvalidArgumentException("$rel doesn't exist.");
        }
        $lines = file($p, FILE_IGNORE_NEW_LINES) ?: [];
        $start = max(1, $start);
        $end = min(count($lines), $end ?? $start + 299);
        $out = '';
        for ($i = $start; $i <= $end; $i++) {
            $out .= str_pad((string) $i, 5, ' ', STR_PAD_LEFT) . '  ' . $lines[$i - 1] . "\n";
        }
        if ($end < count($lines)) {
            $out .= "… file has " . count($lines) . " lines; read more with start=" . ($end + 1);
        }
        return $out ?: '(empty file)';
    }

    private function search(string $pattern, string $rel): string
    {
        $dir = $this->path($rel);
        if (Proc::which('rg')) {
            $r = Proc::run(['rg', '-n', '--max-count', '20', '-g', '!.lobe', '-e', $pattern, $dir], null, 20);
            $root = rtrim($this->sandbox->root, '/') . '/';
            return str_replace($root, '', $r['out']) ?: 'No matches.';
        }
        $hits = [];
        foreach (self::projectFiles($dir) as $f) {
            foreach (file($f) ?: [] as $n => $line) {
                if (@preg_match('~' . str_replace('~', '\~', $pattern) . '~', $line)) {
                    $hits[] = substr($f, strlen($this->sandbox->root) + 1) . ':' . ($n + 1) . ':' . rtrim($line);
                    if (count($hits) >= 200) {
                        break 2;
                    }
                }
            }
        }
        return implode("\n", $hits) ?: 'No matches.';
    }

    private function writeFile(string $rel, string $content): string
    {
        $p = $this->path($rel);
        if (!is_dir(dirname($p))) {
            mkdir(dirname($p), 0o755, true);
        }
        $existed = is_file($p);
        file_put_contents($p, $content);
        return ($existed ? 'Overwrote ' : 'Created ') . $rel . ' (' . substr_count($content, "\n") + 1 . ' lines).';
    }

    private function editFile(string $rel, string $find, string $replace): string
    {
        $p = $this->path($rel);
        if (!is_file($p)) {
            throw new \InvalidArgumentException("$rel doesn't exist. Use write_file to create it.");
        }
        $src = (string) file_get_contents($p);
        $count = substr_count($src, $find);
        if ($count === 0) {
            // Help the model: show the closest line.
            $first = trim(strtok($find, "\n") ?: '');
            $hint = '';
            foreach (explode("\n", $src) as $n => $line) {
                if ($first !== '' && similar_text(trim($line), $first) > strlen($first) * 0.7) {
                    $hint = " The closest line is $rel:" . ($n + 1) . ': ' . trim($line);
                    break;
                }
            }
            throw new \InvalidArgumentException("\"find\" text wasn't found in $rel. Read the file and copy the text exactly.$hint");
        }
        if ($count > 1) {
            throw new \InvalidArgumentException("\"find\" matches $count places in $rel. Include more surrounding lines so it matches once.");
        }
        file_put_contents($p, str_replace($find, $replace, $src));
        return "Edited $rel.";
    }

    private function runCommand(string $command): string
    {
        $r = $this->sandbox->command($command);
        if (!empty($r['denied'])) {
            return 'The user denied this command. Try a different approach or finish.';
        }
        $out = trim($r['out'] . ($r['err'] !== '' ? "\n[stderr]\n" . $r['err'] : ''));
        $tail = strlen($out) > self::MAX_RESULT ? '…' . substr($out, -self::MAX_RESULT) : $out;
        return "Exit code {$r['code']}" . ($r['timed_out'] ? ' (timed out)' : '') . "\n" . $tail;
    }

    private function callMcp(string $tool, array $args): string
    {
        foreach ($this->mcp as $client) {
            if (str_starts_with($tool, $client->name . '.')) {
                return $client->call(substr($tool, strlen($client->name) + 1), $args);
            }
        }
        throw new \InvalidArgumentException("Unknown tool $tool.");
    }

    private static function clip(string $s): string
    {
        return strlen($s) > self::MAX_RESULT ? substr($s, 0, self::MAX_RESULT) . "\n[cut at " . self::MAX_RESULT . ' characters]' : $s;
    }
}
