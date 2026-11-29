<?php

declare(strict_types=1);

namespace Billium\Contracts\Tests\Unit;

use Billium\Contracts\Contracts\Codec;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;
use RecursiveDirectoryIterator;
use RecursiveIteratorIterator;
use SplFileInfo;

final class PublishedExamplesTest extends TestCase
{
    /** @return iterable<string, array{string}> */
    public static function examples(): iterable
    {
        $directory = dirname(__DIR__, 4).'/docs/contracts/examples';
        foreach (new RecursiveIteratorIterator(new RecursiveDirectoryIterator($directory)) as $file) {
            if ($file instanceof SplFileInfo && $file->isFile() && $file->getExtension() === 'json') {
                yield substr($file->getPathname(), strlen($directory) + 1) => [$file->getPathname()];
            }
        }
    }

    #[DataProvider('examples')]
    public function test_published_envelope_and_its_digest(string $path): void
    {
        $json = file_get_contents($path);
        self::assertIsString($json);
        $codec = new Codec;
        $envelope = $codec->decode($json);
        $digest = $envelope->raw->digest ?? $envelope->raw->contentDigest ?? null;

        self::assertSame($codec->digestOf($envelope), $digest);
        self::assertSame($codec->canonicalize($json), $codec->encode($envelope));
    }
}
