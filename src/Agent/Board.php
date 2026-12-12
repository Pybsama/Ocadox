<?php

declare(strict_types=1);

namespace Lobe\Agent;

use Lobe\Bus;

/**
 * The shared task board. Lobes don't talk to each other directly: each one
 * reads the board (task, plan, what earlier steps did, notes, last failure)
 * and writes back a summary and notes. That keeps every model's context short.
 */
final class Board
{
    public string $task = '';
    /** @var array<string, array> step id => step state */
    public array $steps = [];
    /** @var list<string> */
    public array $notes = [];
    public ?string $lastFailure = null;
    public string $repoMap = '';

    public function __construct(public string $runId) {}

    public function note(string $text): string
    {
        $text = trim($text);
        if ($text !== '') {
            $this->notes[] = $text;
            Bus::emit(['type' => 'note', 'runId' => $this->runId, 'text' => $text, 'from' => 'agent']);
        }
        return 'Noted.';
    }

    public function setStep(array $step): void
    {
        $this->steps[$step['id']] = $step;
        Bus::emit(['type' => 'step', 'runId' => $this->runId, 'step' => $step]);
    }

    /** A compact view of the board for one step's prompt. */
    public function brief(string $forStep): string
    {
        $out = "Task: {$this->task}\n\nPlan:\n";
        foreach ($this->steps as $s) {
            $mark = match ($s['status']) {
                'done' => '[x]',
                'failed' => '[!]',
                default => $s['id'] === $forStep ? '[>]' : '[ ]',
            };
            $out .= "$mark {$s['id']} ({$s['kind']}): {$s['goal']}";
            if (!empty($s['summary'])) {
                $out .= "\n    result: {$s['summary']}";
            }
            $out .= "\n";
        }
        if ($this->notes !== []) {
            $out .= "\nNotes from earlier steps:\n- " . implode("\n- ", array_slice($this->notes, -12)) . "\n";
        }
        if ($this->lastFailure) {
            $out .= "\nThe last check failed with:\n" . $this->lastFailure . "\n";
        }
        return $out;
    }
}
