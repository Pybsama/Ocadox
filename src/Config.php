<?php

declare(strict_types=1);

namespace Lobe;

/**
 * Loads lobe.config.json and fills in defaults.
 *
 * Skills a model can be good at:
 *   plan   – the brain: splits a task into steps
 *   code   – writes and edits code
 *   reason – debugging, design, tricky logic
 *   vision – reads screenshots and UI images
 *   fast   – summaries, commit messages, context compaction
 */
final class Config
{
    public const SKILLS = ['plan', 'code', 'reason', 'vision', 'fast'];

    public const DEFAULTS = [
        'workspace' => '.',
        'backends' => [],
        'models' => [],
        'pins' => [],
        'rules' => [],
        'routing' => 'scores',
        'governor' => [
            'vram_budget_gb' => 22,
            'gpu_power_limit_w' => null,
            'temp_limit_c' => 83,
            'cpu_quota_pct' => null,
            'ram_max_gb' => null,
            'max_concurrency' => 1,
            'pause_when_running' => [],
        ],
        'sandbox' => [
            'mode' => 'none',
            'docker_image' => 'debian:12-slim',
            'network' => false,
            'approval' => 'ask',
            'allowlist' => ['ls', 'cat', 'git status', 'git diff', 'npm test', 'npm run', 'composer test', 'phpunit', 'pytest', 'cargo test', 'cargo check', 'go test'],
            'worktrees' => true,
        ],
        'checker' => ['commands' => [], 'max_retries' => 2],
        'mcp' => [],
        'max_turns' => 16,
        'state_dir' => '.lobe',
    ];

    public array $data;
    public ?string $path;

    public function __construct(array $data, ?string $path = null)
    {
        $this->path = $path;
        $merged = self::DEFAULTS;
        foreach ($data as $k => $v) {
            $merged[$k] = (is_array($v) && isset(self::DEFAULTS[$k]) && is_array(self::DEFAULTS[$k]) && !array_is_list(self::DEFAULTS[$k]) && self::DEFAULTS[$k] !== [])
                ? array_merge(self::DEFAULTS[$k], $v)
                : $v;
        }
        $base = $path ? dirname($path) : getcwd();
        $ws = $merged['workspace'];
        $merged['workspace'] = realpath(str_starts_with($ws, '/') ? $ws : "$base/$ws") ?: $ws;
        foreach ($merged['models'] as &$m) {
            $m['skills'] ??= [];
            $m['ctx'] ??= 8192;
        }
        unset($m);
        $this->data = $merged;
        $this->mergeScores();
        $this->validate();
    }

    public static function find(?string $explicit = null): ?string
    {
        $home = getenv('HOME') ?: '';
        $xdg = getenv('XDG_CONFIG_HOME') ?: "$home/.config";
        foreach ([$explicit, getcwd() . '/lobe.config.json', "$xdg/lobe/config.json"] as $p) {
            if ($p && is_file($p)) {
                return realpath($p) ?: $p;
            }
        }
        return null;
    }

    public static function load(?string $path, array $overrides = []): self
    {
        $raw = $path ? json_decode((string) file_get_contents($path), true, 512, JSON_THROW_ON_ERROR) : [];
        return new self(array_replace($raw, $overrides), $path);
    }

    public function stateDir(): string
    {
        $d = $this->data['workspace'] . '/' . $this->data['state_dir'];
        if (!is_dir($d)) {
            mkdir($d, 0o755, true);
        }
        return $d;
    }

    public function model(string $id): array
    {
        foreach ($this->data['models'] as $m) {
            if ($m['id'] === $id) {
                return $m;
            }
        }
        throw new \InvalidArgumentException("Unknown model \"$id\"");
    }

    public function backend(string $id): array
    {
        foreach ($this->data['backends'] as $b) {
            if ($b['id'] === $id) {
                return $b;
            }
        }
        throw new \InvalidArgumentException("Unknown backend \"$id\"");
    }

    /** Write a change back to the config file (pins, routing mode, governor limits). */
    public function persist(\Closure $patch): void
    {
        if ($this->path === null) {
            return;
        }
        $raw = json_decode((string) file_get_contents($this->path), true) ?: [];
        $patch($raw);
        file_put_contents($this->path, json_encode($raw, JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES) . "\n");
    }

    /** Scores imported from LocalBench live in .lobe/scores.json and win over the config file. */
    private function mergeScores(): void
    {
        $p = $this->data['workspace'] . '/' . $this->data['state_dir'] . '/scores.json';
        if (!is_file($p)) {
            return;
        }
        $scores = json_decode((string) file_get_contents($p), true) ?: [];
        foreach ($this->data['models'] as &$m) {
            $s = $scores[$m['id']] ?? $scores[$m['model']] ?? null;
            if ($s) {
                $m['skills'] = array_merge($m['skills'], $s['skills'] ?? []);
                if (!empty($s['tok_s'])) {
                    $m['tok_s'] = $s['tok_s'];
                }
            }
        }
        unset($m);
    }

    private function validate(): void
    {
        $backends = array_column($this->data['backends'], 'id');
        $ids = [];
        foreach ($this->data['models'] as $m) {
            if (!in_array($m['backend'] ?? null, $backends, true)) {
                throw new \InvalidArgumentException("Model \"{$m['id']}\" uses backend \"" . ($m['backend'] ?? '') . "\", which isn't listed in backends.");
            }
            if (isset($ids[$m['id']])) {
                throw new \InvalidArgumentException("Two models share the id \"{$m['id']}\".");
            }
            $ids[$m['id']] = true;
        }
        foreach ([...$this->data['pins'], ...$this->data['rules']] as $skill => $id) {
            if ($id !== null && !isset($ids[$id])) {
                throw new \InvalidArgumentException("\"$skill\" points at model \"$id\", which isn't listed in models.");
            }
        }
    }
}
