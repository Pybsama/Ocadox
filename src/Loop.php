<?php

declare(strict_types=1);

namespace Lobe;

/**
 * A tiny cooperative scheduler built on PHP Fibers.
 *
 * Boson's window loop and the headless CLI both call tick() many times per
 * second. Work that waits on a model, a process or a timer suspends its fiber
 * instead of blocking, so the window stays responsive while models stream.
 */
final class Loop
{
    /** @var array<int, array{fiber: \Fiber, until: \Closure|null}> */
    private static array $tasks = [];
    private static int $nextId = 1;
    /** @var list<\Closure> */
    private static array $tickers = [];
    private static ?\CurlMultiHandle $multi = null;
    /** @var array<int, array{handle: \CurlHandle, done: bool, error: string|null, onDone: \Closure|null}> */
    private static array $curls = [];

    /** Start a background task. Returns its id. */
    public static function spawn(callable $fn, ?\Closure $onError = null): int
    {
        $id = self::$nextId++;
        $fiber = new \Fiber(function () use ($fn, $onError): void {
            try {
                $fn();
            } catch (\Throwable $e) {
                if ($onError) {
                    $onError($e);
                } else {
                    Bus::log('error', $e->getMessage());
                }
            }
        });
        self::$tasks[$id] = ['fiber' => $fiber, 'until' => null];
        self::resume($id);
        return $id;
    }

    /** Run a callback on every tick (hardware polling, event flushing). */
    public static function every(\Closure $fn): void
    {
        self::$tickers[] = $fn;
    }

    /**
     * Suspend the current fiber until $ready returns true.
     * Outside a fiber (tests, CLI one-shots) it spins the loop instead.
     */
    public static function await(\Closure $ready): void
    {
        if (\Fiber::getCurrent() === null) {
            while (!$ready()) {
                self::tick();
                usleep(1000);
            }
            return;
        }
        \Fiber::suspend($ready);
    }

    public static function sleep(float $seconds): void
    {
        $until = microtime(true) + $seconds;
        self::await(static fn(): bool => microtime(true) >= $until);
    }

    public static function tick(): void
    {
        self::pumpCurl();
        foreach (self::$tickers as $t) {
            try {
                $t();
            } catch (\Throwable $e) {
                Bus::log('error', 'ticker: ' . $e->getMessage());
            }
        }
        foreach (array_keys(self::$tasks) as $id) {
            $task = self::$tasks[$id] ?? null;
            if ($task === null) {
                continue;
            }
            if ($task['until'] === null || ($task['until'])()) {
                self::resume($id);
            }
        }
    }

    public static function busy(): bool
    {
        return self::$tasks !== [];
    }

    private static function resume(int $id): void
    {
        $fiber = self::$tasks[$id]['fiber'];
        $until = $fiber->isStarted() ? $fiber->resume() : $fiber->start();
        if ($fiber->isTerminated()) {
            unset(self::$tasks[$id]);
            return;
        }
        self::$tasks[$id]['until'] = $until instanceof \Closure ? $until : null;
    }

    // ---- non-blocking HTTP via curl_multi ------------------------------------

    /** Add a prepared curl handle and suspend until it finishes. Returns the curl error or null. */
    public static function curl(\CurlHandle $h): ?string
    {
        self::$multi ??= curl_multi_init();
        $key = spl_object_id($h);
        self::$curls[$key] = ['handle' => $h, 'done' => false, 'error' => null, 'onDone' => null];
        curl_multi_add_handle(self::$multi, $h);
        self::await(static fn(): bool => self::$curls[$key]['done']);
        $err = self::$curls[$key]['error'];
        unset(self::$curls[$key]);
        return $err;
    }

    private static function pumpCurl(): void
    {
        if (self::$multi === null || self::$curls === []) {
            return;
        }
        do {
            $status = curl_multi_exec(self::$multi, $running);
        } while ($status === CURLM_CALL_MULTI_PERFORM);
        while ($info = curl_multi_info_read(self::$multi)) {
            $h = $info['handle'];
            $key = spl_object_id($h);
            if (isset(self::$curls[$key])) {
                self::$curls[$key]['done'] = true;
                self::$curls[$key]['error'] = $info['result'] === CURLE_OK ? null : curl_error($h);
            }
            curl_multi_remove_handle(self::$multi, $h);
        }
    }
}
