<?php

declare(strict_types=1);

namespace Lobe;

use Lobe\Agent\Board;
use Lobe\Agent\Tools;

/** Everything belonging to one run of a task. */
final class Run
{
    public string $state = 'planning';
    public bool $stopRequested = false;
    public float $startedAt;
    public ?string $error = null;
    public int $attempt = 0;
    public ?string $planner = null;

    public function __construct(
        public string $id,
        public string $task,
        public Sandbox $sandbox,
        public Board $board,
        public Tools $tools,
    ) {
        $this->startedAt = microtime(true);
    }

    public function checkStopped(): void
    {
        if ($this->stopRequested) {
            throw new StoppedException('Stopped by you.');
        }
    }

    public function summary(): array
    {
        return [
            'id' => $this->id,
            'task' => $this->task,
            'state' => $this->state,
            'error' => $this->error,
            'branch' => $this->sandbox->branch,
            'worktree' => $this->sandbox->isWorktree,
            'steps' => array_values($this->board->steps),
            'notes' => $this->board->notes,
            'started' => $this->startedAt,
        ];
    }
}
