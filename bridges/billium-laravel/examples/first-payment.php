<?php

declare(strict_types=1);

use Billium\Laravel\AllocationReceipt;
use Billium\Laravel\BilliumServiceProvider;
use Billium\Laravel\LedgerClient;
use Billium\Laravel\PaymentObservation;
use Billium\Laravel\ProblemException;
use Dotenv\Dotenv;
use Illuminate\Config\Repository;
use Illuminate\Foundation\Application;

require dirname(__DIR__).'/vendor/autoload.php';

$path = $argv[1] ?? '';
if (!is_file($path) || !is_readable($path)) {
    fwrite(STDERR, "Pass the private environment file printed by tools/bin/local-stand.sh.\n");
    exit(2);
}

// The example must never inherit an application's live target.
$grant = Dotenv::createMutable(dirname($path), basename($path))->load();
if (($grant['BILLIUM_ENVIRONMENT'] ?? null) !== 'test'
    || !preg_match('~\Ahttp://127\.0\.0\.1:[0-9]+\z~', $grant['BILLIUM_ORIGIN'] ?? '')) {
    fwrite(STDERR, "Expected a local test grant.\n");
    exit(2);
}
$app = new Application(dirname(__DIR__));
$app->instance('config', new Repository());
$app->register(BilliumServiceProvider::class);
$client = $app->make(LedgerClient::class);

$fixture = dirname(__DIR__, 3).'/crates/billium-store-pg/tests/fixtures/apply-gap-parked-then-drained.jsonl';
$line = (new SplFileObject($fixture))->fgets();
$observation = PaymentObservation::fromCanonicalJson(rtrim($line, "\r\n"));
try {
    $receipt = $client->observe($observation);
    if (!$receipt instanceof AllocationReceipt) {
        throw new RuntimeException('Expected an applied payment.');
    }
    $status = $client->paymentStatus($observation->operationRef, 'embedded-commerz');
    $found = $client->findReceipt($receipt->receiptRef);
    if ($status->applied?->capturedTotal->amount !== '10.00'
        || $status->applied->capturedTotal->currency !== 'RUB'
        || $found->body !== $receipt->body) {
        throw new RuntimeException('Payment status or receipt differs from the original observation.');
    }
    echo ($receipt->replayed ? 'Replayed ' : 'Accepted ').$receipt->receiptRef.PHP_EOL;
} catch (ProblemException $problem) {
    fwrite(STDERR, "Billium HTTP {$problem->status}\n");
    exit(1);
}
