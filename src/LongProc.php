<?php

declare(strict_types=1);

namespace Lobe;

/**
 * A long-lived process with line-based stdio (used by the MCP client).
 */
final class LongProc
{
    /** @var resource */
    private $proc;
    /** @var array<int, resource> */
    private array $pipes;
    private string $buf = '';

    /** @param list<string> $cmd */
    public function __construct(array $cmd, ?array $env = null, ?string $cwd = null)
    {
        $spec = [0 => ['pipe', 'r'], 1 => ['pipe', 'w'], 2 => ['pipe', 'w']];
        $p = proc_open($cmd, $spec, $pipes, $cwd, $env === null ? null : array_merge(getenv(), $env));
        if (!is_resource($p)) {
            throw new \RuntimeException('could not start ' . implode(' ', $cmd));
        }
        $this->proc = $p;
        $this->pipes = $pipes;
        stream_set_blocking($pipes[1], false);
        stream_set_blocking($pipes[2], false);
    }

    public function write(string $line): void
    {
        fwrite($this->pipes[0], $line . "\n");
        fflush($this->pipes[0]);
    }

    /** Wait for the next stdout line. */
    public function readLine(float $timeout = 30.0): ?string
    {
        $start = microtime(true);
        $line = null;
        Loop::await(function () use (&$line, $start, $timeout): bool {
            $this->buf .= (string) stream_get_contents($this->pipes[1]);
            stream_get_contents($this->pipes[2]);
            $nl = strpos($this->buf, "\n");
            if ($nl !== false) {
                $line = substr($this->buf, 0, $nl);
                $this->buf = substr($this->buf, $nl + 1);
                return true;
            }
            return microtime(true) - $start > $timeout || !proc_get_status($this->proc)['running'];
        });
        return $line;
    }

    public function close(): void
    {
        @fclose($this->pipes[0]);
        @proc_terminate($this->proc);
    }
}
