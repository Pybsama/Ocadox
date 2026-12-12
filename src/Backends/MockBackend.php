<?php

declare(strict_types=1);

namespace Lobe\Backends;

use Lobe\Loop;

/**
 * A scripted backend for demo mode and tests. It needs no GPU and no model,
 * but walks every path a real run takes: planning, routing to different
 * lobes, a malformed tool call that has to be repaired, a command that needs
 * approval, a failed check, and the fix that follows.
 */
final class MockBackend implements BackendInterface
{
    /** @var array<string, float> simulated VRAM per loaded model */
    public static array $loaded = [];

    public function __construct(private array $spec) {}

    public function chat(array $model, array $messages, array $opts = []): array
    {
        $system = is_string($messages[0]['content']) ? $messages[0]['content'] : '';
        $lastUser = '';
        foreach (array_reverse($messages) as $m) {
            if ($m['role'] === 'user') {
                $lastUser = is_string($m['content']) ? $m['content'] : json_encode($m['content']);
                break;
            }
        }
        $turn = count(array_filter($messages, static fn($m) => $m['role'] === 'assistant'));

        if (str_contains($system, '[[lobe:plan]]')) {
            $reply = $this->plan($lastUser);
        } elseif (str_contains($system, '[[lobe:compact]]')) {
            $reply = 'Earlier steps listed the project files and wrote the first draft. Nothing failed.';
        } else {
            $reply = $this->act($system, $lastUser, $turn);
        }
        return $this->stream($reply, $model, $opts);
    }

    public function load(array $model): void
    {
        $gb = (float) ($model['file_gb'] ?? 4.0);
        Loop::sleep(min(2.5, 0.4 + $gb / 12));
        self::$loaded[$model['id']] = $gb + 0.6;
    }

    public function unload(array $model): void
    {
        Loop::sleep(0.2);
        unset(self::$loaded[$model['id']]);
    }

    public function setAdapters(array $model, array $scales): void
    {
        Loop::sleep(0.05);
    }

    private function stream(string $reply, array $model, array $opts): array
    {
        $start = microtime(true);
        $rate = (float) ($model['tok_s'] ?? 40);
        $chunks = preg_split('/(?<=\s)/', $reply) ?: [$reply];
        $n = 0;
        foreach ($chunks as $c) {
            $n++;
            if (isset($opts['onToken'])) {
                ($opts['onToken'])($c);
            }
            Loop::sleep(1 / max(10, $rate));
        }
        return ['text' => $reply, 'tokens' => $n, 'seconds' => microtime(true) - $start];
    }

    private function plan(string $prompt): string
    {
        if (str_contains($prompt, 'The checker failed')) {
            return json_encode(['steps' => [
                ['id' => 'f1', 'kind' => 'code', 'goal' => 'Add the missing lobe-demo/NOTES.md the checker asked for', 'files' => ['lobe-demo/NOTES.md'], 'depends_on' => []],
            ]]);
        }
        $steps = [
            ['id' => 's1', 'kind' => 'reason', 'goal' => 'Look at the project and decide where the new code goes', 'files' => [], 'depends_on' => []],
            ['id' => 's2', 'kind' => 'code', 'goal' => 'Write the main module', 'files' => ['lobe-demo/main.php'], 'depends_on' => ['s1']],
            ['id' => 's3', 'kind' => 'code', 'goal' => 'Write a test for the main module', 'files' => ['lobe-demo/main_test.php'], 'depends_on' => ['s2']],
            ['id' => 's4', 'kind' => 'fast', 'goal' => 'Write a short changelog entry', 'files' => ['lobe-demo/CHANGELOG.md'], 'depends_on' => ['s2']],
        ];
        if (preg_match('/screenshot|ui|image|design/i', $prompt)) {
            array_splice($steps, 1, 0, [['id' => 'v1', 'kind' => 'vision', 'goal' => 'Read the screenshot and list the UI elements to build', 'files' => [], 'depends_on' => []]]);
        }
        // Brains love wrapping JSON in prose and fences; the repair layer handles it.
        return "Here's the plan:\n```json\n" . json_encode(['steps' => $steps], JSON_PRETTY_PRINT) . "\n```";
    }

    private function act(string $system, string $lastUser, int $turn): string
    {
        preg_match('/Step goal: (.+)/', $system, $g);
        preg_match('/Files to touch: (.+)/', $system, $f);
        $goal = trim($g[1] ?? 'the step');
        $file = trim(explode(',', $f[1] ?? '')[0] ?? '');
        $isReason = str_contains($system, 'Your role: reason');

        if (str_contains($lastUser, 'was not a valid tool call')) {
            return json_encode(['tool' => 'list_files', 'args' => ['path' => '.']]);
        }
        if ($turn === 0) {
            // Deliberately sloppy: single quotes and a trailing comma.
            return "Sure! {'tool': 'list_files', 'args': {'path': '.',},}";
        }
        if ($isReason) {
            if ($turn === 1) {
                return json_encode(['tool' => 'run_command', 'args' => ['command' => 'git status --short']]);
            }
            return json_encode(['tool' => 'finish', 'args' => ['summary' => "Decided: new code goes in lobe-demo/. ($goal)"]]);
        }
        if ($file !== '' && $file !== 'none' && $turn === 1) {
            $content = str_ends_with($file, '.md')
                ? "# Notes\n\nWritten by a Lobe demo run: $goal.\n"
                : "<?php\n\n// $goal\nfunction lobe_demo(): string\n{\n    return 'hello from a local model';\n}\n";
            return json_encode(['tool' => 'write_file', 'args' => ['path' => $file, 'content' => $content]]);
        }
        return json_encode(['tool' => 'finish', 'args' => ['summary' => "Done: $goal" . ($file ? " ($file)" : '')]]);
    }
}
