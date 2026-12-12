<?php

/**
 * Lobe's test suite. No PHPUnit needed:  php tests/run.php
 */

declare(strict_types=1);

require __DIR__ . '/../src/autoload.php';

use Lobe\Agent\Board;
use Lobe\Agent\Tools;
use Lobe\Bench\LocalBench;
use Lobe\Config;
use Lobe\Engine;
use Lobe\Hw\VramEstimator;
use Lobe\Loop;
use Lobe\Repair;
use Lobe\Sandbox;

$passed = 0;
$failed = 0;
function test(string $name, Closure $fn): void
{
    global $passed, $failed;
    try {
        $fn();
        $passed++;
        echo "  ok   $name\n";
    } catch (Throwable $e) {
        $failed++;
        echo "  FAIL $name\n       {$e->getMessage()} (" . basename($e->getFile()) . ":{$e->getLine()})\n";
    }
}
function eq(mixed $a, mixed $b, string $msg = ''): void
{
    if ($a !== $b) {
        throw new RuntimeException(($msg ? "$msg: " : '') . 'expected ' . var_export($b, true) . ', got ' . var_export($a, true));
    }
}
function tmpRepo(): string
{
    $d = sys_get_temp_dir() . '/lobe-test-' . bin2hex(random_bytes(4));
    mkdir($d);
    exec('cd ' . escapeshellarg($d) . ' && git init -q && echo hi > README.md && git add . && git -c user.name=t -c user.email=t@t commit -qm init');
    return $d;
}
function demoConfig(string $ws, array $over = []): Config
{
    $raw = json_decode((string) file_get_contents(__DIR__ . '/../config/demo.config.json'), true);
    return new Config(array_replace($raw, ['workspace' => $ws], $over));
}

echo "Repair\n";
test('parses clean JSON', fn() => eq(Repair::json('{"a": 1}'), ['a' => 1]));
test('finds JSON inside prose and fences', fn() => eq(Repair::json("Sure!\n```json\n{\"a\": [1, 2]}\n```\nDone."), ['a' => [1, 2]]));
test('fixes single quotes and trailing commas', fn() => eq(Repair::json("{'tool': 'x', 'args': {'p': '.',},}"), ['tool' => 'x', 'args' => ['p' => '.']]));
test('fixes Python literals and unquoted keys', fn() => eq(Repair::json('{ok: True, v: None}'), ['ok' => true, 'v' => null]));
test('keeps apostrophes inside double-quoted strings', fn() => eq(Repair::json('{"t": "it\'s fine",}'), ['t' => "it's fine"]));
test('closes JSON cut off at the end', fn() => eq(Repair::json('{"tool": "finish", "args": {"summary": "ok"'), ['tool' => 'finish', 'args' => ['summary' => 'ok']]));
test('strips <think> blocks', fn() => eq(Repair::json('<think>{"no": 1}</think>{"yes": 1}'), ['yes' => 1]));
$tools = ['read_file' => ['required' => ['path']], 'finish' => ['required' => ['summary']]];
test('normalizes OpenAI-style function calls', fn() => eq(Repair::toolCall('{"function": {"name": "read_file", "arguments": "{\"path\": \"a.php\"}"}}', $tools), ['tool' => 'read_file', 'args' => ['path' => 'a.php']]));
test('corrects a near-miss tool name', fn() => eq(Repair::toolCall('{"tool": "readfile", "args": {"path": "x"}}', $tools)['tool'], 'read_file'));
test('reports a missing required arg', function () use ($tools) {
    try {
        Repair::toolCall('{"tool": "read_file", "args": {}}', $tools);
        throw new RuntimeException('no error');
    } catch (InvalidArgumentException $e) {
        eq(str_contains($e->getMessage(), '"path"'), true);
    }
});

echo "VRAM estimates\n";
test('exact KV cache from architecture', function () {
    // 2 × 64 layers × 32768 ctx × 8 kv heads × 128 dim × 2 bytes = 8.59 GB
    $e = VramEstimator::estimate(['file_gb' => 19.0, 'ctx' => 32768, 'layers' => 64, 'kv_heads' => 8, 'head_dim' => 128]);
    eq($e['kv'], 8.59);
    eq($e['exact'], true);
});
test('q8 KV halves the cache', function () {
    $a = VramEstimator::estimate(['params_b' => 14, 'quant_bits' => 4.5, 'ctx' => 16384]);
    $b = VramEstimator::estimate(['params_b' => 14, 'quant_bits' => 4.5, 'ctx' => 16384, 'kv_bits' => 8]);
    eq(round($a['kv'] / 2, 2), $b['kv']);
});
test('max context grows with budget', fn() => eq(VramEstimator::maxContext(['file_gb' => 9, 'params_b' => 14, 'ctx' => 1], 12) < VramEstimator::maxContext(['file_gb' => 9, 'params_b' => 14, 'ctx' => 1], 20), true));

echo "Routing\n";
$ws = tmpRepo();
test('scores pick the best skill', function () use ($ws) {
    $e = new Engine(demoConfig($ws), true);
    eq($e->router->route('code')['model'], 'coder-24b');
    eq($e->router->route('vision')['model'], 'eyes-7b');
    eq($e->router->route('plan')['model'], 'brain-7b');
});
test('pins beat scores', function () use ($ws) {
    $e = new Engine(demoConfig($ws, ['pins' => ['code' => 'reasoner-14b']]), true);
    eq($e->router->route('code')['model'], 'reasoner-14b');
});
test('rules mode uses the table', function () use ($ws) {
    $e = new Engine(demoConfig($ws, ['routing' => 'rules', 'rules' => ['reason' => 'coder-24b']]), true);
    eq($e->router->route('reason')['model'], 'coder-24b');
});
test('models that do not fit are skipped', function () use ($ws) {
    $cfg = demoConfig($ws);
    $cfg->data['governor']['vram_budget_gb'] = 12;
    $e = new Engine($cfg, true);
    eq($e->router->route('code')['model'] !== 'coder-24b', true);
});
test('learned mode lets history overrule benchmarks', function () use ($ws) {
    $e = new Engine(demoConfig($ws, ['routing' => 'learned']), true);
    for ($i = 0; $i < 12; $i++) {
        $e->history->record('coder-24b', 'code', false);
        $e->history->record('reasoner-14b', 'code', true);
    }
    eq($e->router->route('code')['model'], 'reasoner-14b');
    @unlink($e->cfg->stateDir() . '/history.json');
});

echo "Scheduler\n";
test('evicts least recently used to fit the budget', function () use ($ws) {
    $e = new Engine(demoConfig($ws), true);
    $s = $e->scheduler;
    foreach (['coder-24b', 'reasoner-14b', 'eyes-7b'] as $id) {
        $s->acquire($id);
        $s->release($id);
        if ($s->used() > $s->budget() + 0.001) {
            throw new RuntimeException("over budget after loading $id");
        }
    }
    eq($s->isResident('coder-24b'), false, 'coder should have been evicted');
    eq($s->isResident('eyes-7b'), true);
});
test('refuses a model bigger than the budget', function () use ($ws) {
    $cfg = demoConfig($ws);
    $cfg->data['governor']['vram_budget_gb'] = 8;
    $e = new Engine($cfg, true);
    try {
        $e->scheduler->acquire('coder-24b');
        throw new RuntimeException('no error');
    } catch (RuntimeException $x) {
        eq(str_contains($x->getMessage(), 'VRAM budget'), true);
    }
});

echo "Tools and sandbox\n";
test('blocks paths outside the project', function () use ($ws) {
    $e = new Engine(demoConfig($ws), true);
    $sb = new Sandbox($e->cfg, $e->governor, 't1');
    $tools = new Tools($sb, new Board('t1'));
    eq($tools->call('read_file', ['path' => '../../etc/passwd'])['ok'], false);
    eq($tools->call('read_file', ['path' => '.git/config'])['ok'], false);
    eq($tools->call('read_file', ['path' => 'README.md'])['ok'], true);
});
test('edit_file needs a unique match', function () use ($ws) {
    $e = new Engine(demoConfig($ws), true);
    $sb = new Sandbox($e->cfg, $e->governor, 't2');
    $tools = new Tools($sb, new Board('t2'));
    $tools->call('write_file', ['path' => 'x.txt', 'content' => "a\na\nb\n"]);
    eq($tools->call('edit_file', ['path' => 'x.txt', 'find' => 'a', 'replace' => 'c'])['ok'], false);
    eq($tools->call('edit_file', ['path' => 'x.txt', 'find' => "a\nb", 'replace' => 'z'])['ok'], true);
    eq(file_get_contents("$ws/x.txt"), "a\nz\n");
    unlink("$ws/x.txt");
});
test('commands outside the allowlist wait for approval', function () use ($ws) {
    $e = new Engine(demoConfig($ws, ['sandbox' => ['approval' => 'allowlist', 'allowlist' => ['echo']]]), true);
    $sb = new Sandbox($e->cfg, $e->governor, 't3');
    eq(trim($sb->command('echo hi')['out']), 'hi');
    $result = null;
    Loop::spawn(function () use ($sb, &$result) {
        $result = $sb->command('rm -rf nothing-here');
    });
    eq(count(Sandbox::$pending), 1, 'should be waiting');
    Sandbox::answer(array_key_first(Sandbox::$pending), false);
    Loop::await(function () use (&$result) { return $result !== null; });
    eq($result['denied'] ?? false, true);
});

echo "LocalBench import\n";
test('maps categories to skills and averages', function () use ($ws) {
    $f = "$ws/bench.json";
    file_put_contents($f, json_encode([
        ['model' => 'coder-24b', 'category' => 'humaneval', 'score' => 0.8],
        ['model' => 'coder-24b', 'category' => 'mbpp', 'score' => 0.9, 'tok_s' => 40],
        ['model' => 'coder-24b', 'category' => 'poetry', 'score' => 50],
    ]));
    $e = new Engine(demoConfig($ws), true);
    $r = LocalBench::import($f, $e->cfg->stateDir());
    eq($r['scores']['coder-24b']['skills']['code'], 85.0);
    eq($r['scores']['coder-24b']['tok_s'], 40.0);
    eq($r['unmapped'], ['poetry']);
    eq((float) demoConfig($ws)->model('coder-24b')['skills']['code'], 85.0, 'config merges imported scores');
    unlink($e->cfg->stateDir() . '/scores.json');
});

echo "End to end (demo backend)\n";
test('plans, routes, checkpoints, fails a check, fixes it and passes', function () {
    $ws = tmpRepo();
    $e = new Engine(demoConfig($ws, ['sandbox' => ['approval' => 'auto', 'worktrees' => true]]), true);
    $id = $e->startRun('add a greeting module')['runId'];
    $run = $e->runs[$id];
    $start = microtime(true);
    while (!in_array($run->state, ['done', 'failed', 'stopped'], true)) {
        Loop::tick();
        usleep(500);
        if (microtime(true) - $start > 90) {
            throw new RuntimeException('timed out');
        }
    }
    eq($run->state, 'done', (string) $run->error);
    eq($run->attempt, 1, 'one fix round');
    eq(is_file($run->sandbox->root . '/lobe-demo/NOTES.md'), true);
    eq(is_file("$ws/lobe-demo/NOTES.md"), false, 'main checkout untouched before merge');
    eq($e->merge($id)['ok'], true);
    eq(is_file("$ws/lobe-demo/NOTES.md"), true, 'merged');
    $e->discard($id);
});

echo "\n$passed passed, $failed failed\n";
exit($failed ? 1 : 0);
