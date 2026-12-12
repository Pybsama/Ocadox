<?php

declare(strict_types=1);

namespace Lobe;

use Lobe\Hw\Governor;

/**
 * Where a run's work happens, and how its commands are allowed to run.
 *
 *  - Each run gets its own git worktree on a "lobe/run-<id>" branch, so your
 *    checked-out branch is never touched until you merge.
 *  - Every finished step is a checkpoint commit, so any step can be undone.
 *  - Commands go through the approval policy (ask / allowlist / auto), then run
 *    inside bubblewrap or Docker with the network off, under the governor's
 *    CPU and memory caps.
 */
final class Sandbox
{
    public string $root;
    public ?string $branch = null;
    public ?string $base = null;
    public bool $isWorktree = false;

    /** @var array<string, array{run: string, command: string, decided: ?bool}> */
    public static array $pending = [];
    /** @var list<string> prefixes allowed for the rest of this session */
    public static array $sessionAllow = [];

    public function __construct(private Config $cfg, private Governor $gov, public string $runId)
    {
        $this->root = $cfg->data['workspace'];
    }

    public function prepare(): void
    {
        $ws = $this->cfg->data['workspace'];
        if (!$this->cfg->data['sandbox']['worktrees'] || !$this->isGitRepo($ws)) {
            if (!$this->isGitRepo($ws)) {
                Bus::emit(['type' => 'note', 'runId' => $this->runId, 'text' => 'This folder isn\'t a git repository, so the run edits files in place and steps can\'t be undone. Run "git init" and commit to get worktrees and checkpoints.']);
            }
            return;
        }
        $head = $this->git(['rev-parse', 'HEAD'], $ws);
        if ($head['code'] !== 0) {
            Bus::emit(['type' => 'note', 'runId' => $this->runId, 'text' => 'The repository has no commits yet, so the run edits files in place. Make a first commit to get worktrees.']);
            return;
        }
        $this->ensureExcluded($ws);
        $this->base = trim($head['out']);
        $this->branch = 'lobe/run-' . $this->runId;
        $dir = $this->cfg->stateDir() . '/worktrees/' . $this->runId;
        $r = $this->git(['worktree', 'add', '-q', '-b', $this->branch, $dir, $this->base], $ws);
        if ($r['code'] !== 0) {
            throw new \RuntimeException('Could not create a worktree: ' . trim($r['err']));
        }
        $this->root = $dir;
        $this->isWorktree = true;
        $dirty = $this->git(['status', '--porcelain'], $ws);
        if (trim($dirty['out']) !== '') {
            Bus::emit(['type' => 'note', 'runId' => $this->runId, 'text' => 'You have uncommitted changes. The run starts from your last commit and won\'t see them.']);
        }
    }

    /** Commit whatever the step changed. Returns the short hash, or null if nothing changed. */
    public function checkpoint(string $message): ?string
    {
        if (!$this->isWorktree) {
            return null;
        }
        $this->git(['add', '-A'], $this->root);
        if (trim($this->git(['status', '--porcelain'], $this->root)['out']) === '') {
            return null;
        }
        $this->git(['-c', 'user.name=Lobe', '-c', 'user.email=lobe@localhost', 'commit', '-q', '-m', $message], $this->root);
        return trim($this->git(['rev-parse', '--short', 'HEAD'], $this->root)['out']);
    }

    public function diff(): string
    {
        if (!$this->isWorktree) {
            return trim($this->git(['diff'], $this->root)['out']);
        }
        $this->git(['add', '-A'], $this->root);
        return $this->git(['diff', '--cached', $this->base], $this->root)['out'];
    }

    /** Throw away the most recent checkpoint. */
    public function undo(): bool
    {
        if (!$this->isWorktree) {
            return false;
        }
        $head = trim($this->git(['rev-parse', 'HEAD'], $this->root)['out']);
        if ($head === $this->base) {
            return false;
        }
        $this->git(['reset', '-q', '--hard', 'HEAD~1'], $this->root);
        return true;
    }

    /** Bring the run's changes into your project as staged, uncommitted changes. */
    public function merge(): array
    {
        if (!$this->isWorktree) {
            return ['ok' => true, 'message' => 'The run already edited your files in place.'];
        }
        $this->checkpoint('lobe: final changes');
        $r = $this->git(['merge', '--squash', $this->branch], $this->cfg->data['workspace']);
        return $r['code'] === 0
            ? ['ok' => true, 'message' => 'Merged. The changes are staged in your project for you to review and commit.']
            : ['ok' => false, 'message' => 'Merge failed: ' . trim($r['err'] ?: $r['out'])];
    }

    public function discard(): void
    {
        if (!$this->isWorktree) {
            return;
        }
        $ws = $this->cfg->data['workspace'];
        $this->git(['worktree', 'remove', '--force', $this->root], $ws);
        $this->git(['branch', '-D', $this->branch], $ws);
        $this->isWorktree = false;
    }

    /**
     * Run a shell command for an agent, after approval.
     * @return array{code: int, out: string, err: string, timed_out: bool, denied?: bool}
     */
    public function command(string $command, float $timeout = 180, bool $preApproved = false): array
    {
        if (!$preApproved && !$this->approve($command)) {
            return ['code' => 126, 'out' => '', 'err' => 'You denied this command.', 'timed_out' => false, 'denied' => true];
        }
        $sb = $this->cfg->data['sandbox'];
        $root = $this->root;
        $argv = match ($sb['mode']) {
            'bwrap' => array_values(array_filter([
                'bwrap', '--ro-bind', '/', '/', '--dev', '/dev', '--proc', '/proc', '--tmpfs', '/tmp',
                '--bind', $root, $root, '--chdir', $root,
                $sb['network'] ? null : '--unshare-net', '--die-with-parent', '--',
                'bash', '-lc', $command,
            ])),
            'docker' => [
                'docker', 'run', '--rm', '-v', "$root:/work", '-w', '/work',
                ...($sb['network'] ? [] : ['--network', 'none']),
                $sb['docker_image'], 'bash', '-lc', $command,
            ],
            default => ['bash', '-lc', $command],
        };
        return Proc::run($this->gov->wrap($argv), $root, $timeout);
    }

    private function approve(string $command): bool
    {
        $sb = $this->cfg->data['sandbox'];
        if ($sb['approval'] === 'auto') {
            return true;
        }
        $trimmed = ltrim($command);
        foreach ([...$sb['allowlist'], ...self::$sessionAllow] as $prefix) {
            if ($sb['approval'] === 'allowlist' || in_array($prefix, self::$sessionAllow, true)) {
                if ($trimmed === $prefix || str_starts_with($trimmed, $prefix . ' ')) {
                    if (!preg_match('/[;&|`$<>]/', $trimmed)) {
                        return true;
                    }
                }
            }
        }
        $id = bin2hex(random_bytes(4));
        self::$pending[$id] = ['run' => $this->runId, 'command' => $command, 'decided' => null];
        Bus::emit(['type' => 'approval', 'id' => $id, 'runId' => $this->runId, 'command' => $command]);
        Loop::await(static fn(): bool => self::$pending[$id]['decided'] !== null);
        $ok = self::$pending[$id]['decided'];
        unset(self::$pending[$id]);
        return $ok;
    }

    /** Answer an approval request from the UI or CLI. */
    public static function answer(string $id, bool $allow, bool $always = false): void
    {
        if (!isset(self::$pending[$id])) {
            return;
        }
        if ($allow && $always) {
            $first = strtok(trim(self::$pending[$id]['command']), ' ');
            if ($first !== false) {
                self::$sessionAllow[] = $first;
            }
        }
        self::$pending[$id]['decided'] = $allow;
        Bus::emit(['type' => 'approval-done', 'id' => $id, 'allowed' => $allow]);
    }

    private function isGitRepo(string $dir): bool
    {
        return $this->git(['rev-parse', '--is-inside-work-tree'], $dir)['code'] === 0;
    }

    private function ensureExcluded(string $ws): void
    {
        $gitDir = trim($this->git(['rev-parse', '--git-common-dir'], $ws)['out']);
        if ($gitDir === '') {
            return;
        }
        $gitDir = str_starts_with($gitDir, '/') ? $gitDir : "$ws/$gitDir";
        $exclude = "$gitDir/info/exclude";
        $line = '/' . trim($this->cfg->data['state_dir'], '/') . '/';
        $current = is_file($exclude) ? (string) file_get_contents($exclude) : '';
        if (!str_contains($current, $line)) {
            @mkdir(dirname($exclude), 0o755, true);
            file_put_contents($exclude, rtrim($current) . "\n$line\n");
        }
    }

    private function git(array $args, string $cwd): array
    {
        return Proc::run(['git', ...$args], $cwd, 60);
    }
}
