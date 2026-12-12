<?php

declare(strict_types=1);

namespace Lobe\Hw;

use Lobe\Backends\MockBackend;
use Lobe\Bus;
use Lobe\Loop;
use Lobe\Proc;

/** Samples GPU, CPU and RAM every couple of seconds and emits "hw" events. */
final class Monitor
{
    public array $last = [];
    private bool $hasSmi;
    private int $cpuCount;

    public function __construct(private array $watchProcesses = [], private bool $demo = false)
    {
        $this->hasSmi = Proc::which('nvidia-smi') !== null;
        $this->cpuCount = max(1, preg_match_all('/^processor\s*:/m', (string) @file_get_contents('/proc/cpuinfo')));
    }

    public function start(float $interval = 2.0): void
    {
        Loop::spawn(function () use ($interval): void {
            while (true) {
                $this->last = $this->sample();
                Bus::emit(['type' => 'hw', 'sample' => $this->last]);
                Loop::sleep($interval);
            }
        });
    }

    public function setWatch(array $names): void
    {
        $this->watchProcesses = $names;
    }

    public function sample(): array
    {
        return [
            'gpu' => $this->gpu(),
            'cpu_load' => (float) explode(' ', (string) @file_get_contents('/proc/loadavg'))[0],
            'cpu_count' => $this->cpuCount,
            ...$this->ram(),
            'busy_processes' => $this->busy(),
            'gpu_apps' => $this->gpuApps(),
        ];
    }

    private function gpu(): ?array
    {
        if ($this->hasSmi) {
            $r = Proc::run(['nvidia-smi', '--query-gpu=name,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw,power.limit', '--format=csv,noheader,nounits'], null, 5);
            if ($r['code'] === 0 && ($line = strtok($r['out'], "\n")) !== false) {
                $c = array_map('trim', explode(',', $line));
                return [
                    'name' => $c[0],
                    'vram_used_gb' => round((float) $c[1] / 1024, 2),
                    'vram_total_gb' => round((float) $c[2] / 1024, 2),
                    'util_pct' => (float) $c[3],
                    'temp_c' => (float) $c[4],
                    'power_w' => (float) $c[5],
                    'power_limit_w' => (float) $c[6],
                ];
            }
        }
        if ($this->demo) {
            $used = 0.4 + array_sum(MockBackend::$loaded);
            $busy = count(MockBackend::$loaded) > 0;
            return [
                'name' => 'Simulated RTX 3090',
                'vram_used_gb' => round($used, 2),
                'vram_total_gb' => 24.0,
                'util_pct' => $busy ? random_int(55, 97) : random_int(0, 4),
                'temp_c' => $busy ? random_int(62, 71) : 41,
                'power_w' => $busy ? random_int(230, 300) : 28,
                'power_limit_w' => 300,
            ];
        }
        return null;
    }

    private function gpuApps(): array
    {
        if (!$this->hasSmi) {
            return [];
        }
        $r = Proc::run(['nvidia-smi', '--query-compute-apps=pid,process_name,used_memory', '--format=csv,noheader,nounits'], null, 5);
        $apps = [];
        foreach (array_filter(explode("\n", $r['out'])) as $line) {
            [$pid, $name, $mem] = array_map('trim', explode(',', $line) + [2 => '0']);
            $apps[] = ['pid' => (int) $pid, 'name' => basename($name), 'gb' => round((float) $mem / 1024, 2)];
        }
        return $apps;
    }

    private function ram(): array
    {
        $info = (string) @file_get_contents('/proc/meminfo');
        preg_match('/MemTotal:\s+(\d+)/', $info, $t);
        preg_match('/MemAvailable:\s+(\d+)/', $info, $a);
        $total = (int) ($t[1] ?? 0) / 1048576;
        $avail = (int) ($a[1] ?? 0) / 1048576;
        return ['ram_used_gb' => round($total - $avail, 1), 'ram_total_gb' => round($total, 1)];
    }

    /** Which of the watched process names are running right now. */
    private function busy(): array
    {
        if ($this->watchProcesses === []) {
            return [];
        }
        $want = array_map('strtolower', $this->watchProcesses);
        $found = [];
        foreach (glob('/proc/[0-9]*/comm') ?: [] as $f) {
            $name = strtolower(trim((string) @file_get_contents($f)));
            foreach ($want as $w) {
                if ($name !== '' && str_contains($name, $w)) {
                    $found[$w] = true;
                }
            }
        }
        return array_keys($found);
    }
}
