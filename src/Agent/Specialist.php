<?php

declare(strict_types=1);

namespace Lobe\Agent;

use Lobe\Bus;
use Lobe\Context\Budget;
use Lobe\Engine;
use Lobe\Repair;
use Lobe\Run;

/**
 * One lobe working on one step: a short tool-calling loop.
 *
 * The protocol is deliberately simple so small models can follow it: every
 * reply is a single JSON object {"tool": ..., "args": ...}. When the backend
 * supports it, output is constrained to that shape; when it doesn't, or the
 * model still slips, the repair layer fixes it or tells the model exactly
 * what was wrong.
 */
final class Specialist
{
    private const MAX_BAD_REPLIES = 3;

    public function __construct(private Engine $engine, private Run $run) {}

    /** @return string summary of the step */
    public function work(array $step): string
    {
        $model = $this->engine->cfg->model($step['model']);
        $tools = $this->run->tools;
        $specs = $tools->specs();

        $messages = [
            ['role' => 'system', 'content' => $this->systemPrompt($step, $model)],
            ['role' => 'user', 'content' => $this->firstMessage($step, $model)],
        ];
        $schema = [
            'type' => 'object',
            'properties' => [
                'tool' => ['type' => 'string', 'enum' => array_keys($specs)],
                'args' => ['type' => 'object'],
            ],
            'required' => ['tool', 'args'],
        ];

        $bad = 0;
        $maxTurns = (int) $this->engine->cfg->data['max_turns'];
        for ($turn = 0; $turn < $maxTurns; $turn++) {
            $this->run->checkStopped();
            if (Budget::needsCompaction($messages, (int) $model['ctx'])) {
                $messages = Budget::compact($messages, fn(string $t) => $this->engine->summarize($t, $this->run));
                Bus::emit(['type' => 'note', 'runId' => $this->run->id, 'text' => "Compacted {$step['model']}'s context to stay inside its window."]);
            }

            $reply = $this->engine->chat($model, $messages, [
                'schema' => $schema,
                'onToken' => fn(string $t) => Bus::emit(['type' => 'token', 'runId' => $this->run->id, 'stepId' => $step['id'], 'model' => $model['id'], 'text' => $t]),
            ]);

            try {
                $call = Repair::toolCall($reply['text'], $specs);
                $bad = 0;
                if (Repair::$lastRepaired) {
                    Bus::emit(['type' => 'repair', 'runId' => $this->run->id, 'stepId' => $step['id'], 'model' => $model['id'], 'error' => 'Fixed malformed JSON in the reply', 'fixed' => true]);
                }
            } catch (\InvalidArgumentException $e) {
                $bad++;
                Bus::emit(['type' => 'repair', 'runId' => $this->run->id, 'stepId' => $step['id'], 'model' => $model['id'], 'error' => $e->getMessage()]);
                if ($bad >= self::MAX_BAD_REPLIES) {
                    throw new \RuntimeException("{$model['id']} couldn't produce a valid tool call after " . self::MAX_BAD_REPLIES . ' tries.');
                }
                $messages[] = ['role' => 'assistant', 'content' => $reply['text']];
                $messages[] = ['role' => 'user', 'content' => "Your last reply was not a valid tool call: {$e->getMessage()}\nReply with exactly one JSON object and nothing else, for example:\n{\"tool\": \"read_file\", \"args\": {\"path\": \"README.md\"}}"];
                continue;
            }

            $messages[] = ['role' => 'assistant', 'content' => json_encode($call, JSON_UNESCAPED_SLASHES)];
            if ($call['tool'] === 'finish') {
                return (string) ($call['args']['summary'] ?? 'Done.');
            }
            $result = $tools->call($call['tool'], $call['args']);
            Bus::emit(['type' => 'tool', 'runId' => $this->run->id, 'stepId' => $step['id'], 'tool' => $call['tool'], 'args' => self::preview($call['args']), 'ok' => $result['ok'], 'result' => substr($result['result'], 0, 600)]);
            $messages[] = ['role' => 'user', 'content' => ($result['ok'] ? "Result of {$call['tool']}:\n" : "{$call['tool']} failed:\n") . $result['result']];
        }
        throw new \RuntimeException("{$model['id']} used all $maxTurns turns without finishing the step.");
    }

    private function systemPrompt(array $step, array $model): string
    {
        $role = match ($step['kind']) {
            'code' => 'You write and edit code. Make the smallest correct change. Match the existing style.',
            'reason' => 'You investigate and decide. Read code, run safe commands, and leave clear notes for the coders. Edit only when the step asks for it.',
            'vision' => 'You read images (screenshots, mockups) and describe exactly what is there so others can build it. Leave notes.',
            'fast' => 'You do quick writing jobs: docs, changelogs, commit messages, small summaries.',
            default => 'You complete the step.',
        };
        return "You are one part of a team of local models working on a software project.\n"
            . "Your role: {$step['kind']}. $role\n\n"
            . "Step goal: {$step['goal']}\n"
            . 'Files to touch: ' . ($step['files'] ? implode(', ', $step['files']) : 'none named') . "\n\n"
            . "Tools:\n" . $this->run->tools->describe() . "\n"
            . "Rules:\n"
            . "- Reply with exactly ONE JSON object: {\"tool\": \"<name>\", \"args\": {...}}. No prose, no code fences.\n"
            . "- Read a file before editing it. Prefer edit_file for small changes, write_file for new files.\n"
            . "- Stay inside this step. Leave notes for later steps with the note tool.\n"
            . "- When the step is done, call finish with a short summary.\n";
    }

    private function firstMessage(array $step, array $model): array|string
    {
        $text = $this->run->board->brief($step['id'])
            . "\nProject outline:\n" . ($this->run->board->repoMap ?: '(empty project)')
            . "\n\nStart on step {$step['id']}.";
        if ($step['kind'] !== 'vision' || empty($model['vision'])) {
            return $text;
        }
        $parts = [['type' => 'text', 'text' => $text]];
        foreach ($step['files'] as $f) {
            $p = $this->run->sandbox->root . '/' . ltrim($f, '/');
            $ext = strtolower(pathinfo($f, PATHINFO_EXTENSION));
            if (in_array($ext, ['png', 'jpg', 'jpeg', 'webp', 'gif'], true) && is_file($p) && filesize($p) < 8_000_000) {
                $mime = $ext === 'jpg' ? 'image/jpeg' : "image/$ext";
                $parts[] = ['type' => 'image_url', 'image_url' => ['url' => "data:$mime;base64," . base64_encode((string) file_get_contents($p))]];
            }
        }
        return $parts;
    }

    private static function preview(array $args): array
    {
        foreach ($args as $k => $v) {
            if (is_string($v) && strlen($v) > 200) {
                $args[$k] = substr($v, 0, 200) . '…';
            }
        }
        return $args;
    }
}
