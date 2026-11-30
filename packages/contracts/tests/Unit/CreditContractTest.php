<?php

declare(strict_types=1);

use Billium\Contracts\Contracts\Codec;
use Billium\Contracts\Contracts\SpecRevision;
use Billium\Contracts\Exceptions\ProblemException;

it('pins the credit revision to its canonical packaged specifications', function (): void {
    $revision = SpecRevision::CURRENT;
    expect($revision)->toBe('2027-01');
    $root = dirname(__DIR__, 2).'/resources/spec/'.$revision;
    $bundle = [];
    foreach (['envelopes', 'schemas'] as $name) {
        $bundle[$name] = json_decode((string) file_get_contents("{$root}/{$name}.json"), false, 512, JSON_THROW_ON_ERROR);
    }
    $codec = Codec::forRevision($revision);
    expect('sha256:'.hash('sha256', $codec->canonicalize($bundle)))->toBe(SpecRevision::HASHES[$revision])
        ->and($codec->supportedUnits())->toContain('credit');
});

it('decodes the signed credit vectors at their pinned revision', function (string $name): void {
    $file = dirname(__DIR__, 4).'/fixtures/vectors/revisions/2027-01/'.$name.'.json';
    $vector = json_decode((string) file_get_contents($file), true, 64, JSON_THROW_ON_ERROR);
    $wire = $vector['script'][0]['args']['json_text'];
    $codec = Codec::forRevision('2027-01');
    $decoded = $codec->decode($wire);
    expect($codec->digestOf($decoded))->toBe($vector['expect'][0]['ok']['digest']);
    foreach (['2026-10', '2026-12'] as $revision) {
        $old = Codec::forRevision($revision);
        expect($old->supportedUnits())->not->toContain('credit');
        expect(fn () => $old->decode($wire))->toThrow(ProblemException::class);
    }
})->with(['usage/metric-credit', 'usage/usage-fact-credit-scale4', 'rating/price-credit-per-1', 'rating/price-credit-tiered', 'capabilities/capabilities-v2']);
