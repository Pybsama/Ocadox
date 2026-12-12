<?php

declare(strict_types=1);

namespace Lobe\Mcp;

use Lobe\Bus;
use Lobe\LongProc;

/**
 * A minimal Model Context Protocol client over stdio (JSON-RPC, one message
 * per line). Tools from each server show up to the agents as
 * "<server>.<tool>".
 */
final class McpClient
{
    public array $tools = [];
    private ?LongProc $proc = null;
    private int $id = 0;

    public function __construct(public string $name, private array $spec) {}

    public function start(string $cwd): bool
    {
        try {
            $this->proc = new LongProc([$this->spec['command'], ...($this->spec['args'] ?? [])], $this->spec['env'] ?? null, $cwd);
            $this->request('initialize', [
                'protocolVersion' => '2025-06-18',
                'capabilities' => new \stdClass(),
                'clientInfo' => ['name' => 'lobe', 'version' => '0.1.0'],
            ]);
            $this->proc->write(json_encode(['jsonrpc' => '2.0', 'method' => 'notifications/initialized']));
            $this->tools = $this->request('tools/list', new \stdClass())['tools'] ?? [];
            Bus::log('info', "MCP server {$this->name}: " . count($this->tools) . ' tools.');
            return true;
        } catch (\Throwable $e) {
            Bus::log('warn', "MCP server {$this->name} didn't start: " . $e->getMessage());
            $this->proc?->close();
            $this->proc = null;
            return false;
        }
    }

    public function call(string $tool, array $args): string
    {
        $r = $this->request('tools/call', ['name' => $tool, 'arguments' => $args ?: new \stdClass()]);
        $text = [];
        foreach ($r['content'] ?? [] as $c) {
            $text[] = ($c['type'] ?? '') === 'text' ? $c['text'] : '[' . ($c['type'] ?? 'content') . ']';
        }
        $out = implode("\n", $text);
        if (!empty($r['isError'])) {
            throw new \RuntimeException($out ?: 'The MCP tool reported an error.');
        }
        return $out;
    }

    private function request(string $method, array|object $params): array
    {
        if ($this->proc === null) {
            throw new \RuntimeException("MCP server {$this->name} isn't running.");
        }
        $id = ++$this->id;
        $this->proc->write(json_encode(['jsonrpc' => '2.0', 'id' => $id, 'method' => $method, 'params' => $params]));
        while (true) {
            $line = $this->proc->readLine(60);
            if ($line === null) {
                throw new \RuntimeException("No reply to $method.");
            }
            $msg = json_decode($line, true);
            if (!is_array($msg) || ($msg['id'] ?? null) !== $id) {
                continue; // notifications or logs
            }
            if (isset($msg['error'])) {
                throw new \RuntimeException($msg['error']['message'] ?? 'error');
            }
            return $msg['result'] ?? [];
        }
    }

    public function stop(): void
    {
        $this->proc?->close();
    }
}
