<?php

declare(strict_types=1);

namespace Lobe;

/** Run a process without blocking the loop. */
final class Proc
{
    /**
     * @param list<string>|string $cmd argv list (preferred) or a shell string
     * @return array{code: int, out: string, err: string, timed_out: bool}
     */
    public static function run(array|string $cmd, ?string $cwd = null, float $timeout = 120.0, ?string $stdin = null, int $maxBytes = 200_000): array
    {
        $spec = [0 => ['pipe', 'r'], 1 => ['pipe', 'w'], 2 => ['pipe', 'w']];
        $p = @proc_open($cmd, $spec, $pipes, $cwd);
        if (!is_resource($p)) {
            return ['code' => 127, 'out' => '', 'err' => 'could not start: ' . (is_array($cmd) ? implode(' ', $cmd) : $cmd), 'timed_out' => false];
        }
        if ($stdin !== null) {
            fwrite($pipes[0], $stdin);
        }
        fclose($pipes[0]);
        stream_set_blocking($pipes[1], false);
        stream_set_blocking($pipes[2], false);

        $out = $err = '';
        $start = microtime(true);
        $timedOut = false;
        $code = -1;
        Loop::await(static function () use (&$out, &$err, $pipes, $p, $start, $timeout, &$timedOut, &$code, $maxBytes): bool {
            $out .= (string) stream_get_contents($pipes[1]);
            $err .= (string) stream_get_contents($pipes[2]);
            if (strlen($out) > $maxBytes) {
                $out = substr($out, 0, $maxBytes) . "\n[output truncated]";
            }
            $st = proc_get_status($p);
            if (!$st['running']) {
                $code = $st['exitcode'];
                $out .= (string) stream_get_contents($pipes[1]);
                $err .= (string) stream_get_contents($pipes[2]);
                return true;
            }
            if (microtime(true) - $start > $timeout) {
                proc_terminate($p, 9);
                $timedOut = true;
                $code = 124;
                return true;
            }
            return false;
        });
        fclose($pipes[1]);
        fclose($pipes[2]);
        proc_close($p);
        return ['code' => $code, 'out' => $out, 'err' => $err, 'timed_out' => $timedOut];
    }

    public static function which(string $bin): ?string
    {
        foreach (explode(PATH_SEPARATOR, (string) getenv('PATH')) as $dir) {
            if ($dir !== '' && is_executable("$dir/$bin")) {
                return "$dir/$bin";
            }
        }
        return null;
    }
}
