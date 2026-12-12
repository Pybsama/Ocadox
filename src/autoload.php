<?php

declare(strict_types=1);

// Lets the headless CLI run without Composer. The desktop app uses Composer's autoloader.
spl_autoload_register(static function (string $class): void {
    if (!str_starts_with($class, 'Lobe\\')) {
        return;
    }
    $file = __DIR__ . '/' . str_replace('\\', '/', substr($class, 5)) . '.php';
    if (is_file($file)) {
        require $file;
    }
});
