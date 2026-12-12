<?php

declare(strict_types=1);

namespace Lobe\Hw;

use Lobe\Bus;
use Lobe\Loop;
use Lobe\Proc;

/**
 * Hardware limits.
 *
 *  - VRAM budget: the scheduler never loads past it.
 *  - GPU power cap: nvidia-smi -pl (needs root or a sudoers rule).
 *  - Temperature limit: new model work waits while the GPU is too hot.
 *  - Pause when running: new model work waits while a game or renderer runs.
 *  - Manual pause.
 *  - Concurrency: how many model requests run at once.
 *  - CPU and RAM caps for agent commands, through a systemd user scope (cgroups v2).
 */
final class Governor
{
    public array $limits;
    public bool $manualPause = false;
    /** @var list<string> */
    public array $reasons = [];
    private int $inFlight = 0;

    public function __construct(array $limits, private Monitor $monitor)
    {
        $this->limits = $limits;
    }

    public function start(): void
    {
        Loop::spawn(function (): void {
            while (true) {
                $this->evaluate();
                Loop::sleep(1.0);
            }
        });
        if (!empty($this->limits['gpu_power_limit_w'])) {
            Loop::spawn(fn() => $this->applyPowerLimit((int) $this->limits['gpu_power_limit_w']));
        }
    }

    public function update(array $patch): void
    {
        $before = $this->limits['gpu_power_limit_w'] ?? null;
        foreach ($patch as $k => $v) {
            if ($k === 'paused') {
                $this->manualPause = (bool) $v;
                continue;
            }
            if (array_key_exists($k, $this->limits)) {
                $this->limits[$k] = $v;
            }
        }
        if (isset($patch['pause_when_running'])) {
            $this->monitor->setWatch((array) $patch['pause_when_running']);
        }
        if (($this->limits['gpu_power_limit_w'] ?? null) !== $before && !empty($this->limits['gpu_power_limit_w'])) {
            Loop::spawn(fn() => $this->applyPowerLimit((int) $this->limits['gpu_power_limit_w']));
        }
        $this->evaluate();
    }

    public function paused(): bool
    {
        return $this->reasons !== [];
    }

    /** Wait until model work is allowed, then take a concurrency slot. */
    public function acquire(): void
    {
        Loop::await(fn(): bool => !$this->paused() && $this->inFlight < max(1, (int) $this->limits['max_concurrency']));
        $this->inFlight++;
    }

    public function release(): void
    {
        $this->inFlight = max(0, $this->inFlight - 1);
    }

    /**
     * Wrap an agent command so it runs under CPU and memory caps.
     * @param list<string> $argv
     * @return list<string>
     */
    public function wrap(array $argv): array
    {
        $props = [];
        if (!empty($this->limits['cpu_quota_pct'])) {
            $props[] = '-p';
            $props[] = 'CPUQuota=' . (int) $this->limits['cpu_quota_pct'] . '%';
        }
        if (!empty($this->limits['ram_max_gb'])) {
            $props[] = '-p';
            $props[] = 'MemoryMax=' . (float) $this->limits['ram_max_gb'] . 'G';
        }
        if ($props === [] || Proc::which('systemd-run') === null) {
            return $argv;
        }
        return ['systemd-run', '--user', '--scope', '--quiet', '--collect', ...$props, '--', ...$argv];
    }

    private function evaluate(): void
    {
        $reasons = [];
        if ($this->manualPause) {
            $reasons[] = 'Paused by you';
        }
        $s = $this->monitor->last;
        foreach ($s['busy_processes'] ?? [] as $p) {
            $reasons[] = "$p is running";
        }
        $limit = $this->limits['temp_limit_c'] ?? null;
        if ($limit && isset($s['gpu']['temp_c']) && $s['gpu']['temp_c'] >= $limit) {
            $reasons[] = "GPU at {$s['gpu']['temp_c']}°C (limit {$limit}°C)";
        }
        if ($reasons !== $this->reasons) {
            $this->reasons = $reasons;
            Bus::emit(['type' => 'governor', 'paused' => $reasons !== [], 'reasons' => $reasons, 'limits' => $this->limits]);
        }
    }

    private function applyPowerLimit(int $watts): void
    {
        if (Proc::which('nvidia-smi') === null) {
            Bus::log('warn', 'GPU power cap needs nvidia-smi, which isn\'t installed.');
            return;
        }
        $r = Proc::run(['sudo', '-n', 'nvidia-smi', '-pl', (string) $watts], null, 10);
        if ($r['code'] !== 0) {
            Bus::log('warn', "Couldn't set the GPU power cap to {$watts} W. It needs root: add a sudoers rule for nvidia-smi -pl, or run it once yourself.");
            return;
        }
        Bus::log('info', "GPU power cap set to {$watts} W.");
    }
}
