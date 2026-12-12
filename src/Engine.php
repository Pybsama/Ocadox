<?php

declare(strict_types=1);

namespace Lobe;

use Lobe\Agent\Board;
use Lobe\Agent\Tools;
use Lobe\Backends\BackendInterface;
use Lobe\Backends\MockBackend;
use Lobe\Backends\OpenAiBackend;
use Lobe\Brain\Orchestrator;
use Lobe\Hw\Governor;
use Lobe\Hw\Monitor;
use Lobe\Hw\VramEstimator;
use Lobe\Mcp\McpClient;

/**
 * Wires everything together and exposes the API that the desktop window,
 * the browser UI and the CLI all use. Every public method here returns plain
 * arrays so it can cross into JavaScript as-is.
 */
final class Engine
{
    public Monitor $monitor;
    public Governor $governor;
    public Scheduler $scheduler;
    public Router $router;
    public History $history;
    /** @var array<string, BackendInterface> */
    public array $backends = [];
    /** @var array<string, Run> */
    public array $runs = [];
    /** @var list<McpClient> */
    public array $mcp = [];

    public function __construct(public Config $cfg, public bool $demo = false)
    {
        foreach ($cfg->data['backends'] as $b) {
            $this->backends[$b['id']] = $b['kind'] === 'mock' ? new MockBackend($b) : new OpenAiBackend($b);
        }
        $this->monitor = new Monitor($cfg->data['governor']['pause_when_running'], $demo);
        $this->governor = new Governor($cfg->data['governor'], $this->monitor);
        $this->scheduler = new Scheduler($cfg, $this->backends, $this->governor);
        $this->history = new History($cfg->stateDir());
        $this->router = new Router($cfg, $this->scheduler, $this->history);
    }

    public function start(): void
    {
        $this->monitor->start();
        $this->governor->start();
        $this->scheduler->warmResidents();
        foreach ($this->cfg->data['mcp'] as $spec) {
            $client = new McpClient($spec['name'], $spec);
            Loop::spawn(function () use ($client): void {
                if ($client->start($this->cfg->data['workspace'])) {
                    $this->mcp[] = $client;
                }
            });
        }
    }

    /** Every model request goes through here so the governor sees it. */
    public function chat(array $model, array $messages, array $opts = []): array
    {
        $this->governor->acquire();
        try {
            return $this->scheduler->backendFor($model)->chat($model, $messages, $opts);
        } finally {
            $this->governor->release();
        }
    }

    /** Context compaction, done by the fast lobe. */
    public function summarize(string $text, Run $run): string
    {
        $route = $this->router->route('fast');
        $model = $this->cfg->model($route['model']);
        $this->scheduler->acquire($route['model'], $route['adapter']);
        try {
            return trim($this->chat($model, [
                ['role' => 'system', 'content' => '[[lobe:compact]] Summarize this agent transcript in under 150 words. Keep file names, decisions, errors and what is left to do.'],
                ['role' => 'user', 'content' => $text],
            ], ['max_tokens' => 400])['text']);
        } finally {
            $this->scheduler->release($route['model']);
        }
    }

    // ---- API -------------------------------------------------------------------

    public function startRun(string $task): array
    {
        $task = trim($task);
        if ($task === '') {
            throw new \InvalidArgumentException('Describe what you want built first.');
        }
        $id = date('His') . '-' . bin2hex(random_bytes(2));
        $sandbox = new Sandbox($this->cfg, $this->governor, $id);
        $board = new Board($id);
        $board->task = $task;
        $run = new Run($id, $task, $sandbox, $board, new Tools($sandbox, $board, $this->mcp));
        $this->runs[$id] = $run;
        Bus::emit(['type' => 'run', 'runId' => $id, 'state' => 'planning', 'task' => $task]);
        Loop::spawn(fn() => (new Orchestrator($this))->execute($run));
        return ['runId' => $id];
    }

    public function stopRun(string $id): array
    {
        $this->run($id)->stopRequested = true;
        foreach (Sandbox::$pending as $aid => $p) {
            if ($p['run'] === $id) {
                Sandbox::answer($aid, false);
            }
        }
        return ['ok' => true];
    }

    public function state(): array
    {
        $models = [];
        foreach ($this->cfg->data['models'] as $m) {
            $est = VramEstimator::estimate($m);
            $models[] = [
                'id' => $m['id'],
                'model' => $m['model'],
                'backend' => $m['backend'],
                'ctx' => $m['ctx'],
                'skills' => $m['skills'],
                'tok_s' => $m['tok_s'] ?? null,
                'vision' => !empty($m['vision']),
                'resident_pref' => !empty($m['resident']),
                'adapters' => array_map(static fn($a) => $a['name'], $m['adapters'] ?? []),
                'vram' => $est,
                'fits' => $est['total'] <= $this->scheduler->budget(),
                'max_ctx' => VramEstimator::maxContext($m, $this->scheduler->budget()),
                'loaded' => isset($this->scheduler->resident[$m['id']]),
                'adapter' => $this->scheduler->resident[$m['id']]['adapter'] ?? null,
                'history' => $this->history->data[$m['id']] ?? [],
            ];
        }
        return [
            'workspace' => $this->cfg->data['workspace'],
            'demo' => $this->demo,
            'models' => $models,
            'pins' => (object) $this->cfg->data['pins'],
            'routing' => $this->cfg->data['routing'],
            'governor' => [
                'limits' => $this->governor->limits,
                'paused' => $this->governor->paused(),
                'reasons' => $this->governor->reasons,
                'manual' => $this->governor->manualPause,
            ],
            'sandbox' => $this->cfg->data['sandbox'],
            'checker' => $this->cfg->data['checker'],
            'hw' => $this->monitor->last,
            'vram' => ['used' => round($this->scheduler->used(), 2), 'budget' => $this->scheduler->budget()],
            'runs' => array_map(static fn(Run $r) => $r->summary(), array_values($this->runs)),
            'pending' => array_map(static fn($p, $id) => ['id' => $id, 'runId' => $p['run'], 'command' => $p['command']], Sandbox::$pending, array_keys(Sandbox::$pending)),
            'mcp' => array_map(static fn(McpClient $c) => ['name' => $c->name, 'tools' => count($c->tools)], $this->mcp),
        ];
    }

    public function approve(string $id, bool $allow, bool $always = false): array
    {
        Sandbox::answer($id, $allow, $always);
        return ['ok' => true];
    }

    public function setGovernor(array $patch): array
    {
        $allowed = ['vram_budget_gb', 'gpu_power_limit_w', 'temp_limit_c', 'cpu_quota_pct', 'ram_max_gb', 'max_concurrency', 'pause_when_running', 'paused'];
        $patch = array_intersect_key($patch, array_flip($allowed));
        $this->governor->update($patch);
        unset($patch['paused']);
        if ($patch) {
            $this->cfg->persist(static function (array &$raw) use ($patch): void {
                $raw['governor'] = array_merge($raw['governor'] ?? [], $patch);
            });
        }
        return $this->state()['governor'];
    }

    public function pin(string $skill, ?string $modelId): array
    {
        if (!in_array($skill, Config::SKILLS, true)) {
            throw new \InvalidArgumentException("Unknown skill $skill.");
        }
        if ($modelId) {
            $this->cfg->model($modelId);
            $this->cfg->data['pins'][$skill] = $modelId;
        } else {
            unset($this->cfg->data['pins'][$skill]);
        }
        $this->cfg->persist(function (array &$raw) use ($skill, $modelId): void {
            if ($modelId) {
                $raw['pins'][$skill] = $modelId;
            } else {
                unset($raw['pins'][$skill]);
            }
        });
        return ['pins' => (object) $this->cfg->data['pins']];
    }

    public function setRouting(string $mode): array
    {
        if (!in_array($mode, ['rules', 'scores', 'learned'], true)) {
            throw new \InvalidArgumentException("Unknown routing mode $mode.");
        }
        $this->cfg->data['routing'] = $mode;
        $this->cfg->persist(static function (array &$raw) use ($mode): void {
            $raw['routing'] = $mode;
        });
        return ['routing' => $mode];
    }

    /** Preview where a skill would go right now, without running anything. */
    public function preview(string $skill): array
    {
        return $this->router->route($skill);
    }

    public function diff(string $id): array
    {
        return ['diff' => $this->run($id)->sandbox->diff()];
    }

    public function undo(string $id): array
    {
        return ['ok' => $this->run($id)->sandbox->undo(), 'diff' => $this->run($id)->sandbox->diff()];
    }

    public function merge(string $id): array
    {
        $r = $this->run($id)->sandbox->merge();
        if ($r['ok']) {
            $this->run($id)->state = 'merged';
            Bus::emit(['type' => 'run', 'runId' => $id, 'state' => 'merged', 'detail' => $r['message']]);
        }
        return $r;
    }

    public function discard(string $id): array
    {
        $this->run($id)->sandbox->discard();
        $this->run($id)->state = 'discarded';
        Bus::emit(['type' => 'run', 'runId' => $id, 'state' => 'discarded']);
        return ['ok' => true];
    }

    public function loadModel(string $id): array
    {
        Loop::spawn(function () use ($id): void {
            $this->scheduler->acquire($id);
            $this->scheduler->release($id);
        }, static fn(\Throwable $e) => Bus::log('error', $e->getMessage()));
        return ['ok' => true];
    }

    public function unloadModel(string $id): array
    {
        Loop::spawn(fn() => $this->scheduler->unload($id));
        return ['ok' => true];
    }

    private function run(string $id): Run
    {
        return $this->runs[$id] ?? throw new \InvalidArgumentException("No run $id.");
    }

    /** Names of API methods the UI may call. */
    public const API = ['state', 'startRun', 'stopRun', 'approve', 'setGovernor', 'pin', 'setRouting', 'preview', 'diff', 'undo', 'merge', 'discard', 'loadModel', 'unloadModel'];
}
