<?php

/**
 * Lobe desktop app (Boson PHP).
 *
 *   composer install
 *   php app.php                 # uses ./lobe.config.json or ~/.config/lobe/config.json
 *   php app.php --demo          # no GPU or models needed
 *   php app.php --config=path/to/lobe.config.json
 *
 * Boson runs the window loop; Lobe's fiber loop is ticked from Boson's poller,
 * so models stream and agents run without freezing the window.
 */

declare(strict_types=1);

use Boson\Application;
use Boson\ApplicationCreateInfo;
use Boson\Component\Http\Response;
use Boson\Component\Http\Static\FilesystemStaticProvider;
use Boson\WebView\Api\Schemes\Event\SchemeRequestReceive;
use Boson\WebView\WebViewCreateInfo;
use Boson\Window\WindowCreateInfo;
use Lobe\Bus;
use Lobe\Config;
use Lobe\Engine;
use Lobe\Loop;

require __DIR__ . '/vendor/autoload.php';

$opts = getopt('', ['demo', 'config:', 'workspace:', 'devtools']);
$demo = isset($opts['demo']);

try {
    $cfg = $demo
        ? Config::load(__DIR__ . '/config/demo.config.json', ['workspace' => $opts['workspace'] ?? getcwd()])
        : Config::load(Config::find($opts['config'] ?? null), isset($opts['workspace']) ? ['workspace' => $opts['workspace']] : []);
} catch (\Throwable $e) {
    fwrite(STDERR, "Lobe couldn't load its config: {$e->getMessage()}\nRun `php bin/lobe init` to create one, or start with --demo.\n");
    exit(1);
}

$engine = new Engine($cfg, $demo);

$app = new Application(new ApplicationCreateInfo(
    schemes: ['lobe'],
    debug: false,
    window: new WindowCreateInfo(
        title: 'Lobe',
        width: 1440,
        height: 900,
        webview: new WebViewCreateInfo(devTools: isset($opts['devtools'])),
    ),
));

// ---- UI files over the lobe:// scheme -----------------------------------------
$static = new FilesystemStaticProvider([__DIR__ . '/ui']);
$app->on(static function (SchemeRequestReceive $e) use ($static): void {
    $e->response = $static->findFileByRequest($e->request)
        ?? new Response((string) file_get_contents(__DIR__ . '/ui/index.html'));
});

// ---- JS → PHP: one async call bridge ------------------------------------------
// The UI calls lobeBridge.call(id, method, args). The work runs in a fiber and the
// answer comes back through window.lobeResolve(id, ok, result), so long jobs
// (git, model loads) never block the window.
$app->webview->bind('lobeBridge.call', static function (string $id, string $method, array $args = []) use ($engine, $app): void {
    if (!in_array($method, Engine::API, true)) {
        $app->webview->eval('window.lobeResolve(' . json_encode($id) . ', false, ' . json_encode("Unknown method $method") . ')');
        return;
    }
    Loop::spawn(static function () use ($id, $method, $args, $engine, $app): void {
        try {
            $result = $engine->{$method}(...array_values($args));
            $js = 'window.lobeResolve(' . json_encode($id) . ', true, ' . json_encode($result, JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE) . ')';
        } catch (\Throwable $e) {
            $js = 'window.lobeResolve(' . json_encode($id) . ', false, ' . json_encode($e->getMessage()) . ')';
        }
        $app->webview->eval($js);
    });
});

// ---- PHP → JS: batched events -------------------------------------------------
$queue = [];
Bus::on(static function (array $e) use (&$queue): void {
    $last = count($queue) - 1;
    // Merge consecutive token events from the same step to keep eval calls small.
    if ($e['type'] === 'token' && $last >= 0 && $queue[$last]['type'] === 'token' && $queue[$last]['stepId'] === $e['stepId']) {
        $queue[$last]['text'] .= $e['text'];
        return;
    }
    $queue[] = $e;
});
$lastFlush = 0.0;
Loop::every(static function () use (&$queue, &$lastFlush, $app): void {
    $now = microtime(true);
    if ($queue === [] || $now - $lastFlush < 0.05) {
        return;
    }
    $batch = $queue;
    $queue = [];
    $lastFlush = $now;
    $app->webview->eval('window.lobeEvents && window.lobeEvents(' . json_encode($batch, JSON_UNESCAPED_SLASHES | JSON_INVALID_UTF8_SUBSTITUTE) . ')');
});

// ---- Run Lobe's loop inside Boson's ------------------------------------------
$app->poller->repeat(static fn() => Loop::tick());
$engine->start();

$app->webview->url = 'lobe://app/index.html';
$app->run();
