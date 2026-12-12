<?php

declare(strict_types=1);

namespace Lobe\Brain;

use Lobe\Agent\Specialist;
use Lobe\Bus;
use Lobe\Config;
use Lobe\Engine;
use Lobe\Repair;
use Lobe\Run;
use Lobe\StoppedException;

/**
 * The brain.
 *
 *   1. The planning lobe splits the task into steps, each tagged with the kind
 *      of skill it needs (code, reason, vision, fast).
 *   2. Ready steps are routed to the best lobe. Steps whose lobe is already in
 *      VRAM go first, so models swap as rarely as possible.
 *   3. Each finished step is a checkpoint.
 *   4. The checker runs your test/lint commands. If they fail, the error goes
 *      back to the brain, which plans a fix. Pass/fail is recorded per model,
 *      which is what "learned" routing uses.
 */
final class Orchestrator
{
    private const MAX_STEPS = 8;

    public function __construct(private Engine $engine) {}

    public function execute(Run $run): void
    {
        try {
            $run->sandbox->prepare();
            $run->board->repoMap = \Lobe\Context\RepoMap::build($run->sandbox->root);
            $this->state($run, 'planning');
            $this->addSteps($run, $this->plan($run, $run->task));

            $retries = (int) $this->engine->cfg->data['checker']['max_retries'];
            while (true) {
                $this->state($run, 'running');
                $doneThisAttempt = $this->runSteps($run);
                $check = $this->check($run);
                if ($check === null) {
                    break; // no checker configured
                }
                $this->recordOutcome($run, $doneThisAttempt, $check);
                if ($check['ok']) {
                    $run->board->lastFailure = null;
                    break;
                }
                if ($run->attempt >= $retries) {
                    throw new \RuntimeException("The checks still fail after $retries fix attempts.");
                }
                $run->attempt++;
                $run->board->lastFailure = $check['output'];
                $this->state($run, 'planning', 'Checks failed; planning a fix');
                $this->addSteps($run, $this->plan($run, "The checker failed. Plan the smallest fix.\n\nOriginal task: {$run->task}\n\nFailure:\n{$check['output']}"), 'fix');
            }
            $run->sandbox->checkpoint('lobe: final changes');
            $this->state($run, 'done');
        } catch (StoppedException $e) {
            $run->error = $e->getMessage();
            $this->state($run, 'stopped', $e->getMessage());
        } catch (\Throwable $e) {
            $run->error = $e->getMessage();
            $this->state($run, 'failed', $e->getMessage());
        }
    }

    /** @return list<array> steps */
    private function plan(Run $run, string $prompt): array
    {
        $route = $this->engine->router->route('plan');
        $model = $this->engine->cfg->model($route['model']);
        $run->planner = $route['model'];
        Bus::emit(['type' => 'route', 'runId' => $run->id, 'stepId' => 'plan', 'kind' => 'plan', 'model' => $route['model'], 'reason' => $route['reason'], 'candidates' => $route['candidates']]);

        $schema = [
            'type' => 'object',
            'properties' => ['steps' => ['type' => 'array', 'items' => [
                'type' => 'object',
                'properties' => [
                    'id' => ['type' => 'string'],
                    'kind' => ['type' => 'string', 'enum' => ['code', 'reason', 'vision', 'fast']],
                    'goal' => ['type' => 'string'],
                    'files' => ['type' => 'array', 'items' => ['type' => 'string']],
                    'depends_on' => ['type' => 'array', 'items' => ['type' => 'string']],
                ],
                'required' => ['id', 'kind', 'goal', 'files', 'depends_on'],
            ]]],
            'required' => ['steps'],
        ];
        $system = "[[lobe:plan]] You are the planner for a team of local models.\n"
            . "Split the task into at most " . self::MAX_STEPS . " small steps. Each step has one kind:\n"
            . "- reason: investigate, debug, decide (no big edits)\n- code: write or edit code\n"
            . "- vision: read an image or screenshot named in files\n- fast: docs, changelogs, small text\n"
            . "Name the files each step touches. Use depends_on for order. Prefer fewer, clearer steps.\n"
            . 'Reply with JSON only: {"steps": [{"id": "s1", "kind": "code", "goal": "...", "files": ["..."], "depends_on": []}]}';
        $user = $prompt . "\n\nProject outline:\n" . ($run->board->repoMap ?: '(empty project)');
        if ($run->board->steps) {
            $user .= "\n\nWhat has been done so far:\n" . $run->board->brief('');
        }

        $text = '';
        for ($try = 0; $try < 3; $try++) {
            $msgs = [['role' => 'system', 'content' => $system], ['role' => 'user', 'content' => $user]];
            if ($try > 0) {
                $msgs[] = ['role' => 'assistant', 'content' => $text];
                $msgs[] = ['role' => 'user', 'content' => 'That wasn\'t a valid plan. Reply with only the JSON object described above.'];
            }
            $this->engine->scheduler->acquire($route['model'], $route['adapter']);
            try {
                $text = $this->engine->chat($model, $msgs, [
                    'schema' => $schema,
                    'onToken' => fn(string $t) => Bus::emit(['type' => 'token', 'runId' => $run->id, 'stepId' => 'plan', 'model' => $model['id'], 'text' => $t]),
                ])['text'];
            } finally {
                $this->engine->scheduler->release($route['model']);
            }
            try {
                return $this->validPlan(Repair::json($text));
            } catch (\InvalidArgumentException $e) {
                Bus::emit(['type' => 'repair', 'runId' => $run->id, 'stepId' => 'plan', 'model' => $model['id'], 'error' => $e->getMessage()]);
            }
        }
        throw new \RuntimeException("The planner ({$model['id']}) couldn't produce a valid plan.");
    }

    private function validPlan(array $j): array
    {
        $steps = $j['steps'] ?? (array_is_list($j) ? $j : null);
        if (!is_array($steps) || $steps === []) {
            throw new \InvalidArgumentException('The plan has no steps.');
        }
        $out = [];
        foreach (array_slice($steps, 0, self::MAX_STEPS) as $i => $s) {
            if (!is_array($s) || empty($s['goal'])) {
                throw new \InvalidArgumentException('Every step needs a goal.');
            }
            $kind = in_array($s['kind'] ?? '', Config::SKILLS, true) && $s['kind'] !== 'plan' ? $s['kind'] : 'code';
            $out[] = [
                'id' => (string) ($s['id'] ?? 's' . ($i + 1)),
                'kind' => $kind,
                'goal' => (string) $s['goal'],
                'files' => array_values(array_filter((array) ($s['files'] ?? []), 'is_string')),
                'depends_on' => array_values(array_filter((array) ($s['depends_on'] ?? []), 'is_string')),
            ];
        }
        return $out;
    }

    private function addSteps(Run $run, array $steps, string $prefix = ''): void
    {
        $ids = array_column($steps, 'id');
        foreach ($steps as $s) {
            if ($prefix !== '' || isset($run->board->steps[$s['id']])) {
                $s['id'] = ($prefix ?: 'x') . $run->attempt . '-' . $s['id'];
                $s['depends_on'] = array_map(fn($d) => in_array($d, $ids, true) ? ($prefix ?: 'x') . $run->attempt . '-' . $d : $d, $s['depends_on']);
            }
            // Drop dependencies on steps that don't exist.
            $s['depends_on'] = array_values(array_filter($s['depends_on'], fn($d) => $d !== $s['id']));
            $s['status'] = 'waiting';
            $run->board->steps[$s['id']] = $s;
        }
        $known = array_keys($run->board->steps);
        foreach ($run->board->steps as $id => $s) {
            $run->board->steps[$id]['depends_on'] = array_values(array_intersect($s['depends_on'], $known));
        }
        Bus::emit(['type' => 'plan', 'runId' => $run->id, 'steps' => array_values($run->board->steps)]);
    }

    /** @return list<array> steps completed in this pass */
    private function runSteps(Run $run): array
    {
        $done = [];
        while (true) {
            $run->checkStopped();
            $ready = [];
            $waiting = 0;
            foreach ($run->board->steps as $s) {
                if ($s['status'] !== 'waiting') {
                    continue;
                }
                $waiting++;
                $deps = array_map(fn($d) => $run->board->steps[$d]['status'] ?? 'done', $s['depends_on']);
                if (in_array('failed', $deps, true)) {
                    $s['status'] = 'failed';
                    $s['summary'] = 'Skipped: a step it depends on failed.';
                    $run->board->setStep($s);
                    continue;
                }
                if (array_diff($deps, ['done']) === []) {
                    $ready[] = $s;
                }
            }
            if ($ready === []) {
                if ($waiting > 0 && !$this->anyWaiting($run)) {
                    continue;
                }
                if ($waiting > 0) {
                    throw new \RuntimeException('The plan has steps that wait on each other in a loop.');
                }
                return $done;
            }

            // Route all ready steps, then take one whose lobe is already loaded.
            foreach ($ready as &$s) {
                $r = $this->engine->router->route($s['kind']);
                $s += ['model' => $r['model'], 'adapter' => $r['adapter'], 'reason' => $r['reason'], 'candidates' => $r['candidates']];
            }
            unset($s);
            usort($ready, fn($a, $b) => $this->engine->scheduler->swapCost($a['model']) <=> $this->engine->scheduler->swapCost($b['model']));
            $step = $ready[0];
            Bus::emit(['type' => 'route', 'runId' => $run->id, 'stepId' => $step['id'], 'kind' => $step['kind'], 'model' => $step['model'], 'reason' => $step['reason'], 'candidates' => $step['candidates']]);
            unset($step['candidates']);

            $step['status'] = 'loading';
            $run->board->setStep($step);
            $this->engine->scheduler->acquire($step['model'], $step['adapter']);
            try {
                $step['status'] = 'working';
                $run->board->setStep($step);
                $step['summary'] = (new Specialist($this->engine, $run))->work($step);
                $step['status'] = 'done';
                $step['checkpoint'] = $run->sandbox->checkpoint("lobe {$step['id']} ({$step['model']}): {$step['goal']}");
                $done[] = $step;
            } catch (StoppedException $e) {
                throw $e;
            } catch (\Throwable $e) {
                $step['status'] = 'failed';
                $step['summary'] = $e->getMessage();
                if ($this->engine->cfg->data['checker']['commands']) {
                    $this->engine->history->record($step['model'], $step['kind'], false);
                }
            } finally {
                $this->engine->scheduler->release($step['model']);
            }
            $run->board->setStep($step);
        }
    }

    /**
     * Credit or blame for learned routing. A pass credits every step in the
     * attempt. A failure blames the steps whose files the error mentions; if it
     * mentions none, the plan missed something, so the planner takes the blame.
     */
    private function recordOutcome(Run $run, array $steps, array $check): void
    {
        $h = $this->engine->history;
        if ($check['ok']) {
            foreach ($steps as $s) {
                $h->record($s['model'], $s['kind'], true);
            }
            if ($run->planner) {
                $h->record($run->planner, 'plan', true);
            }
            return;
        }
        $blamed = false;
        foreach ($steps as $s) {
            foreach ($s['files'] as $f) {
                if ($f !== '' && str_contains($check['output'], basename($f)) && is_file($run->sandbox->root . '/' . $f)) {
                    $h->record($s['model'], $s['kind'], false);
                    $blamed = true;
                    break;
                }
            }
        }
        if (!$blamed && $run->planner) {
            $h->record($run->planner, 'plan', false);
        }
    }

    private function anyWaiting(Run $run): bool
    {
        foreach ($run->board->steps as $s) {
            if ($s['status'] === 'waiting') {
                return true;
            }
        }
        return false;
    }

    /** @return array{ok: bool, output: string}|null */
    private function check(Run $run): ?array
    {
        $cmds = $this->engine->cfg->data['checker']['commands'];
        if (!$cmds) {
            return null;
        }
        $this->state($run, 'checking');
        $out = '';
        foreach ($cmds as $cmd) {
            $r = $run->sandbox->command($cmd, 600, true);
            $text = trim($r['out'] . "\n" . $r['err']);
            $ok = $r['code'] === 0;
            Bus::emit(['type' => 'check', 'runId' => $run->id, 'command' => $cmd, 'ok' => $ok, 'output' => substr($text, -3000)]);
            if (!$ok) {
                $out .= "\$ $cmd (exit {$r['code']})\n" . substr($text, -3000) . "\n";
                return ['ok' => false, 'output' => $out];
            }
        }
        return ['ok' => true, 'output' => ''];
    }

    private function state(Run $run, string $state, ?string $detail = null): void
    {
        $run->state = $state;
        Bus::emit(['type' => 'run', 'runId' => $run->id, 'state' => $state, 'task' => $run->task, 'detail' => $detail]);
    }
}
