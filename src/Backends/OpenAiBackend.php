<?php

declare(strict_types=1);

namespace Lobe\Backends;

use Lobe\Loop;

/**
 * Talks to any OpenAI-compatible server: llama.cpp's llama-server, Ollama,
 * vLLM, LM Studio, or a llama-swap proxy in front of several llama-servers.
 *
 * The backend "kind" only changes how loading and unloading work:
 *   ollama     – POST /api/generate with keep_alive to load or free a model
 *   llama-swap – GET /unload frees everything; models load on first request
 *   llamacpp   – one model per server; LoRA adapters via POST /lora-adapters
 *   openai     – generic server, load/unload are no-ops
 */
final class OpenAiBackend implements BackendInterface
{
    public function __construct(private array $spec) {}

    public function chat(array $model, array $messages, array $opts = []): array
    {
        $body = [
            'model' => $model['model'],
            'messages' => $messages,
            'stream' => true,
            'temperature' => $opts['temperature'] ?? 0.2,
        ];
        if (isset($opts['max_tokens'])) {
            $body['max_tokens'] = $opts['max_tokens'];
        }
        if (isset($opts['schema']) && ($model['constrained'] ?? false)) {
            $body['response_format'] = [
                'type' => 'json_schema',
                'json_schema' => ['name' => 'reply', 'strict' => true, 'schema' => $opts['schema']],
            ];
        }
        if ($this->spec['kind'] === 'ollama') {
            $body['options'] = ['num_ctx' => $model['ctx']];
        }

        $text = '';
        $tokens = 0;
        $buffer = '';
        $onToken = $opts['onToken'] ?? null;
        $start = microtime(true);
        $httpError = '';

        $h = $this->handle('/v1/chat/completions', $body);
        curl_setopt($h, CURLOPT_WRITEFUNCTION, function ($ch, string $chunk) use (&$buffer, &$text, &$tokens, $onToken, &$httpError): int {
            $code = curl_getinfo($ch, CURLINFO_RESPONSE_CODE);
            if ($code >= 400) {
                $httpError .= $chunk;
                return strlen($chunk);
            }
            $buffer .= $chunk;
            while (($nl = strpos($buffer, "\n")) !== false) {
                $line = trim(substr($buffer, 0, $nl));
                $buffer = substr($buffer, $nl + 1);
                if (!str_starts_with($line, 'data:')) {
                    continue;
                }
                $data = trim(substr($line, 5));
                if ($data === '[DONE]') {
                    continue;
                }
                $j = json_decode($data, true);
                $delta = $j['choices'][0]['delta']['content'] ?? '';
                if ($delta !== '') {
                    $text .= $delta;
                    $tokens++;
                    if ($onToken) {
                        $onToken($delta);
                    }
                }
                if (isset($j['usage']['completion_tokens'])) {
                    $tokens = (int) $j['usage']['completion_tokens'];
                }
            }
            return strlen($chunk);
        });

        $err = Loop::curl($h);
        if ($err !== null) {
            throw new \RuntimeException("{$this->spec['id']}: $err");
        }
        if ($httpError !== '') {
            throw new \RuntimeException("{$this->spec['id']} returned an error: " . substr($httpError, 0, 400));
        }
        return ['text' => $text, 'tokens' => $tokens, 'seconds' => microtime(true) - $start];
    }

    public function load(array $model): void
    {
        if ($this->spec['kind'] === 'ollama') {
            $this->post('/api/generate', ['model' => $model['model'], 'keep_alive' => '30m', 'options' => ['num_ctx' => $model['ctx']]]);
        } elseif ($this->spec['kind'] === 'llama-swap') {
            // llama-swap starts the right llama-server on the first request; a 1-token request warms it.
            $this->post('/v1/chat/completions', ['model' => $model['model'], 'messages' => [['role' => 'user', 'content' => 'hi']], 'max_tokens' => 1]);
        }
    }

    public function unload(array $model): void
    {
        if ($this->spec['kind'] === 'ollama') {
            $this->post('/api/generate', ['model' => $model['model'], 'keep_alive' => 0]);
        } elseif ($this->spec['kind'] === 'llama-swap') {
            $this->get('/unload');
        }
    }

    public function setAdapters(array $model, array $scales): void
    {
        if ($this->spec['kind'] !== 'llamacpp' && $this->spec['kind'] !== 'llama-swap') {
            return;
        }
        $payload = [];
        foreach ($model['adapters'] ?? [] as $a) {
            $payload[] = ['id' => $a['index'], 'scale' => (float) ($scales[$a['index']] ?? 0.0)];
        }
        $this->post('/lora-adapters', $payload);
    }

    private function handle(string $path, ?array $body): \CurlHandle
    {
        $h = curl_init(rtrim($this->spec['url'], '/') . $path);
        $headers = ['Content-Type: application/json'];
        if (!empty($this->spec['apiKey'])) {
            $headers[] = 'Authorization: Bearer ' . $this->spec['apiKey'];
        }
        curl_setopt_array($h, [
            CURLOPT_HTTPHEADER => $headers,
            CURLOPT_CONNECTTIMEOUT => 5,
            CURLOPT_TIMEOUT => 900,
        ]);
        if ($body !== null) {
            curl_setopt($h, CURLOPT_POST, true);
            curl_setopt($h, CURLOPT_POSTFIELDS, json_encode($body, JSON_UNESCAPED_SLASHES));
        }
        return $h;
    }

    private function post(string $path, array $body): string
    {
        $h = $this->handle($path, $body);
        curl_setopt($h, CURLOPT_RETURNTRANSFER, true);
        $err = Loop::curl($h);
        if ($err !== null) {
            throw new \RuntimeException("{$this->spec['id']}: $err");
        }
        return (string) curl_multi_getcontent($h);
    }

    private function get(string $path): string
    {
        $h = $this->handle($path, null);
        curl_setopt($h, CURLOPT_RETURNTRANSFER, true);
        Loop::curl($h);
        return (string) curl_multi_getcontent($h);
    }
}
