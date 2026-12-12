<?php

declare(strict_types=1);

namespace Lobe\Web;

use Lobe\Bus;
use Lobe\Engine;
use Lobe\Loop;

/**
 * Browser mode: serves the same UI over a local HTTP server, for when you
 * don't want the desktop window (a headless box, a second machine on your
 * LAN through an SSH tunnel, or development).
 *
 *   GET  /                 the UI
 *   GET  /events?t=TOKEN   server-sent events
 *   POST /api/<method>     JSON array of arguments → {"ok": true, "result": ...}
 *
 * It listens on 127.0.0.1 only and every request needs the session token
 * printed at start, so other sites and users can't drive your agents.
 */
final class Server
{
    /** @var resource */
    private $socket;
    /** @var array<int, array{sock: resource, buf: string}> */
    private array $conns = [];
    /** @var array<int, resource> */
    private array $sse = [];
    public string $token;

    public function __construct(private Engine $engine, private string $uiDir, private int $port = 7878, private string $host = '127.0.0.1')
    {
        $this->token = bin2hex(random_bytes(12));
        $sock = @stream_socket_server("tcp://{$host}:{$port}", $errno, $errstr);
        if ($sock === false) {
            throw new \RuntimeException("Couldn't listen on {$host}:{$port}: $errstr");
        }
        stream_set_blocking($sock, false);
        $this->socket = $sock;
        Bus::on(function (array $e): void {
            $this->broadcast($e);
        });
        Loop::every(fn() => $this->poll());
    }

    public function url(): string
    {
        return "http://{$this->host}:{$this->port}/?t={$this->token}";
    }

    private function poll(): void
    {
        while ($c = @stream_socket_accept($this->socket, 0)) {
            stream_set_blocking($c, false);
            $this->conns[(int) $c] = ['sock' => $c, 'buf' => ''];
        }
        foreach ($this->conns as $id => &$conn) {
            $chunk = @fread($conn['sock'], 65536);
            if ($chunk === false || ($chunk === '' && feof($conn['sock']))) {
                @fclose($conn['sock']);
                unset($this->conns[$id]);
                continue;
            }
            $conn['buf'] .= $chunk;
            $end = strpos($conn['buf'], "\r\n\r\n");
            if ($end === false) {
                if (strlen($conn['buf']) > 1_000_000) {
                    @fclose($conn['sock']);
                    unset($this->conns[$id]);
                }
                continue;
            }
            $head = substr($conn['buf'], 0, $end);
            $len = preg_match('/^content-length:\s*(\d+)/im', $head, $m) ? (int) $m[1] : 0;
            if (strlen($conn['buf']) < $end + 4 + $len) {
                continue;
            }
            $body = substr($conn['buf'], $end + 4, $len);
            $sock = $conn['sock'];
            unset($this->conns[$id]);
            $this->handle($sock, $head, $body);
        }
        unset($conn);
    }

    /** @param resource $sock */
    private function handle($sock, string $head, string $body): void
    {
        $lines = explode("\r\n", $head);
        [$method, $target] = explode(' ', $lines[0]) + [1 => '/'];
        $headers = [];
        foreach (array_slice($lines, 1) as $l) {
            [$k, $v] = array_map('trim', explode(':', $l, 2) + [1 => '']);
            $headers[strtolower($k)] = $v;
        }
        $path = parse_url($target, PHP_URL_PATH) ?: '/';
        parse_str((string) parse_url($target, PHP_URL_QUERY), $query);

        // Block DNS-rebinding: only answer to localhost names.
        $hostName = strtolower(explode(':', $headers['host'] ?? '')[0]);
        if (!in_array($hostName, ['127.0.0.1', 'localhost', '[::1]'], true)) {
            $this->respond($sock, 403, 'text/plain', 'Forbidden host');
            return;
        }

        if ($method === 'GET' && $path === '/events') {
            if (($query['t'] ?? '') !== $this->token) {
                $this->respond($sock, 401, 'text/plain', 'Missing token');
                return;
            }
            fwrite($sock, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: keep-alive\r\n\r\n");
            stream_set_blocking($sock, true);
            $this->sse[(int) $sock] = $sock;
            foreach (Bus::history() as $e) {
                $this->send($sock, $e);
            }
            return;
        }

        if ($method === 'POST' && str_starts_with($path, '/api/')) {
            if (($headers['x-lobe-token'] ?? '') !== $this->token) {
                $this->respond($sock, 401, 'application/json', json_encode(['ok' => false, 'error' => 'Missing or wrong token. Open the URL printed in the terminal.']));
                return;
            }
            $name = substr($path, 5);
            $args = json_decode($body ?: '[]', true);
            if (!in_array($name, Engine::API, true) || !is_array($args)) {
                $this->respond($sock, 404, 'application/json', json_encode(['ok' => false, 'error' => "Unknown API method $name"]));
                return;
            }
            Loop::spawn(function () use ($sock, $name, $args): void {
                try {
                    $result = $this->engine->{$name}(...array_values($args));
                    $this->respond($sock, 200, 'application/json', json_encode(['ok' => true, 'result' => $result], JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE));
                } catch (\Throwable $e) {
                    $this->respond($sock, 200, 'application/json', json_encode(['ok' => false, 'error' => $e->getMessage()]));
                }
            });
            return;
        }

        if ($method === 'GET') {
            $this->serveStatic($sock, $path);
            return;
        }
        $this->respond($sock, 405, 'text/plain', 'Method not allowed');
    }

    /** @param resource $sock */
    private function serveStatic($sock, string $path): void
    {
        $rel = $path === '/' ? 'index.html' : ltrim($path, '/');
        $file = realpath($this->uiDir . '/' . $rel);
        $root = realpath($this->uiDir);
        if ($file === false || $root === false || !str_starts_with($file, $root . '/') || !is_file($file)) {
            $this->respond($sock, 404, 'text/plain', 'Not found');
            return;
        }
        $types = ['html' => 'text/html; charset=utf-8', 'css' => 'text/css', 'js' => 'text/javascript', 'woff2' => 'font/woff2', 'svg' => 'image/svg+xml', 'png' => 'image/png'];
        $ext = pathinfo($file, PATHINFO_EXTENSION);
        $this->respond($sock, 200, $types[$ext] ?? 'application/octet-stream', (string) file_get_contents($file));
    }

    /** @param resource $sock */
    private function respond($sock, int $code, string $type, string $body): void
    {
        $text = [200 => 'OK', 401 => 'Unauthorized', 403 => 'Forbidden', 404 => 'Not Found', 405 => 'Method Not Allowed'][$code] ?? 'OK';
        stream_set_blocking($sock, true);
        @fwrite($sock, "HTTP/1.1 $code $text\r\nContent-Type: $type\r\nContent-Length: " . strlen($body) . "\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n" . $body);
        @fclose($sock);
    }

    private function broadcast(array $e): void
    {
        foreach ($this->sse as $id => $s) {
            if (!$this->send($s, $e)) {
                @fclose($s);
                unset($this->sse[$id]);
            }
        }
    }

    /** @param resource $s */
    private function send($s, array $e): bool
    {
        $data = json_encode($e, JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE);
        return @fwrite($s, "data: $data\n\n") !== false && !feof($s);
    }
}
