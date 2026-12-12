<?php

declare(strict_types=1);

namespace Lobe;

/** Pass/fail counts per model per skill, from the checker. Feeds "learned" routing. */
final class History
{
    private string $file;
    /** @var array<string, array<string, array{pass: int, fail: int}>> */
    public array $data = [];

    public function __construct(string $stateDir)
    {
        $this->file = "$stateDir/history.json";
        if (is_file($this->file)) {
            $this->data = json_decode((string) file_get_contents($this->file), true) ?: [];
        }
    }

    public function record(string $model, string $skill, bool $passed): void
    {
        $this->data[$model][$skill] ??= ['pass' => 0, 'fail' => 0];
        $this->data[$model][$skill][$passed ? 'pass' : 'fail']++;
        file_put_contents($this->file, json_encode($this->data, JSON_PRETTY_PRINT));
    }

    /** @return array{pass: int, fail: int} */
    public function get(string $model, string $skill): array
    {
        return $this->data[$model][$skill] ?? ['pass' => 0, 'fail' => 0];
    }
}
