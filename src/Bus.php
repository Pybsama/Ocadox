<?php

declare(strict_types=1);

namespace Lobe;

/**
 * One event stream for everything. The desktop window, the browser UI and the
 * CLI all render from these events.
 *
 * Event shapes (all arrays with a "type" key):
 *   hw, governor, model, run, plan, step, route, token, tool, repair,
 *   approval, approval-done, check, note, log
 */
final class Bus
{
    /** @var list<\Closure(array): void> */
    private static array $listeners = [];
    /** @var list<array> */
    private static array $recent = [];

    public static function on(\Closure $fn): void
    {
        self::$listeners[] = $fn;
    }

    public static function emit(array $event): void
    {
        $event['at'] ??= round(microtime(true), 3);
        if (!in_array($event['type'], ['token', 'hw'], true)) {
            self::$recent[] = $event;
            if (count(self::$recent) > 600) {
                array_shift(self::$recent);
            }
        }
        foreach (self::$listeners as $fn) {
            $fn($event);
        }
    }

    public static function log(string $level, string $text): void
    {
        self::emit(['type' => 'log', 'level' => $level, 'text' => $text]);
    }

    /** Events for a client that connects after things started. */
    public static function history(): array
    {
        return self::$recent;
    }
}
