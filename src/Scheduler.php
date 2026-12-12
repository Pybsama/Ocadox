<?php

declare(strict_types=1);

namespace Lobe;

use Lobe\Backends\BackendInterface;
use Lobe\Hw\Governor;
use Lobe\Hw\VramEstimator;

/**
 * Decides what lives in VRAM.
 *
 *  - Models marked "resident" are loaded at start and never evicted.
 *  - Other models are loaded on demand. When the budget is full, the least
 *    recently used model that isn't busy is unloaded first.
 *  - Models with LoRA adapters switch adapters instead of reloading, which
 *    takes milliseconds rather than seconds.
 */
final class Scheduler
{
    /** @var array<string, array{gb: float, last: float, busy: int, adapter: ?string}> */
    public array $resident = [];
    /** @var array<string, bool> */
    private array $loading = [];

    /** @param array<string, BackendInterface> $backends */
    public function __construct(private Config $cfg, private array $backends, private Governor $gov) {}

    public function budget(): float
    {
        return (float) $this->gov->limits['vram_budget_gb'];
    }

    public function used(): float
    {
        return array_sum(array_column($this->resident, 'gb'));
    }

    public function isResident(string $id): bool
    {
        return isset($this->resident[$id]);
    }

    public function backendFor(array $model): BackendInterface
    {
        return $this->backends[$model['backend']];
    }

    public function warmResidents(): void
    {
        foreach ($this->cfg->data['models'] as $m) {
            if (!empty($m['resident'])) {
                Loop::spawn(function () use ($m): void {
                    $this->acquire($m['id']);
                    $this->release($m['id']);
                });
            }
        }
    }

    /** Make sure a model (and optionally one of its adapters) is loaded, and mark it busy. */
    public function acquire(string $id, ?string $adapter = null): void
    {
        $model = $this->cfg->model($id);
        Loop::await(fn(): bool => !isset($this->loading[$id]));

        if (!isset($this->resident[$id])) {
            $need = VramEstimator::estimate($model)['total'];
            if ($need > $this->budget()) {
                throw new \RuntimeException(sprintf('%s needs about %.1f GB but the VRAM budget is %.1f GB. Lower its context or quantization, or raise the budget.', $id, $need, $this->budget()));
            }
            $pinned = 0.0;
            foreach ($this->resident as $rid => $r) {
                if (!empty($this->cfg->model($rid)['resident'])) {
                    $pinned += $r['gb'];
                }
            }
            if ($need > $this->budget() - $pinned) {
                throw new \RuntimeException(sprintf('%s needs about %.1f GB, but only %.1f GB is left after the always-loaded models. Lower its context, use a smaller quant, or keep fewer models resident.', $id, $need, $this->budget() - $pinned));
            }
            // Wait until enough can be freed (busy models can't be evicted).
            Loop::await(fn(): bool => $this->freeable() + ($this->budget() - $this->used()) >= $need);
            $this->evictFor($need);

            $this->loading[$id] = true;
            Bus::emit(['type' => 'model', 'id' => $id, 'state' => 'loading', 'gb' => $need]);
            try {
                $this->backendFor($model)->load($model);
            } finally {
                unset($this->loading[$id]);
            }
            $this->resident[$id] = ['gb' => $need, 'last' => microtime(true), 'busy' => 0, 'adapter' => null];
            Bus::emit(['type' => 'model', 'id' => $id, 'state' => 'resident', 'gb' => $need]);
        }

        $this->resident[$id]['busy']++;
        $this->resident[$id]['last'] = microtime(true);

        if ($adapter !== $this->resident[$id]['adapter'] && !empty($model['adapters'])) {
            $scales = [];
            foreach ($model['adapters'] as $a) {
                $scales[$a['index']] = $a['name'] === $adapter ? 1.0 : 0.0;
            }
            $this->backendFor($model)->setAdapters($model, $scales);
            $this->resident[$id]['adapter'] = $adapter;
            Bus::emit(['type' => 'model', 'id' => $id, 'state' => 'adapter', 'detail' => $adapter ?? 'base']);
        }
    }

    public function release(string $id): void
    {
        if (isset($this->resident[$id])) {
            $this->resident[$id]['busy'] = max(0, $this->resident[$id]['busy'] - 1);
            $this->resident[$id]['last'] = microtime(true);
        }
    }

    public function unload(string $id): void
    {
        if (!isset($this->resident[$id]) || $this->resident[$id]['busy'] > 0) {
            return;
        }
        $model = $this->cfg->model($id);
        unset($this->resident[$id]);
        $this->backendFor($model)->unload($model);
        Bus::emit(['type' => 'model', 'id' => $id, 'state' => 'unloaded']);
    }

    /** Order candidates so models already in VRAM come first: fewer swaps. */
    public function swapCost(string $id): float
    {
        if (isset($this->resident[$id])) {
            return 0.0;
        }
        $m = $this->cfg->model($id);
        // Roughly: seconds to load from page cache/disk.
        return 1.0 + VramEstimator::estimate($m)['weights'] / 3.0;
    }

    private function freeable(): float
    {
        $gb = 0.0;
        foreach ($this->resident as $id => $r) {
            if ($r['busy'] === 0 && empty($this->cfg->model($id)['resident'])) {
                $gb += $r['gb'];
            }
        }
        return $gb;
    }

    private function evictFor(float $need): void
    {
        $candidates = array_filter(
            $this->resident,
            fn($r, $id) => $r['busy'] === 0 && empty($this->cfg->model($id)['resident']),
            ARRAY_FILTER_USE_BOTH,
        );
        uasort($candidates, static fn($a, $b) => $a['last'] <=> $b['last']);
        foreach (array_keys($candidates) as $id) {
            if ($this->budget() - $this->used() >= $need) {
                return;
            }
            $this->unload((string) $id);
        }
    }
}
