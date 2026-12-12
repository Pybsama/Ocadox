<?php

declare(strict_types=1);

namespace Lobe\Backends;

interface BackendInterface
{
    /**
     * Send a chat request and stream the reply.
     *
     * @param array $model    model entry from the config
     * @param list<array{role: string, content: string|array}> $messages
     * @param array{schema?: array, temperature?: float, max_tokens?: int, onToken?: \Closure(string): void} $opts
     * @return array{text: string, tokens: int, seconds: float}
     */
    public function chat(array $model, array $messages, array $opts = []): array;

    /** Load a model into VRAM ahead of use (no-op where the backend loads on demand). */
    public function load(array $model): void;

    /** Free a model's VRAM. */
    public function unload(array $model): void;

    /** Switch active LoRA adapters: map of adapter index => scale. */
    public function setAdapters(array $model, array $scales): void;
}
