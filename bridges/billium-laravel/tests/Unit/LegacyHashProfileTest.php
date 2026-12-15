<?php

declare(strict_types=1);

use Billium\Laravel\ProblemException;
use Billium\Laravel\ReceiptRecoveryClient;
use Billium\Laravel\Wire\SignatureKeys;
use Billium\Laravel\Wire\SignedTransport;
use Illuminate\Http\Client\Factory;
use PHPUnit\Framework\TestCase;

final class LegacyHashProfileTest extends TestCase
{
    public function testReadOnlyRecoveryAndSignedConflict(): void
    {
        $http = new Factory();
        $pair = sodium_crypto_sign_seed_keypair(str_repeat("\x22", 32));
        $keys = new SignatureKeys('server', str_repeat('22', 32), 'host', str_repeat('00', 32), 'request');
        $transport = new SignedTransport(
            $http, 'http://[::1]:8000', 'host', str_repeat('0b', 32), 'server',
            bin2hex(sodium_crypto_sign_publickey($pair)),
            ['tenant' => 'tenant', 'installation_ref' => 'inst', 'environment' => 'test'],
        );
        $found = '{"receipt":{"hashProfile":"2027-01-legacy-39cf0ef4"},"seller_ref":"seller:A"}';
        $error = '{"code":"legacy_profile_verify_only","status":409,"title":"legacy_profile_verify_only"}';
        $http->fakeSequence()
            ->push($found, 200, [SignatureKeys::HEADER => $keys->sign($found), 'Content-Type' => 'application/json'])
            ->push($error, 409, [SignatureKeys::HEADER => $keys->sign($error), 'Content-Type' => 'application/problem+json']);
        $digest = 'sha256:'.str_repeat('a', 64);
        $receipt = (new ReceiptRecoveryClient($transport))->verifyLegacyReceipt('seller:A', $digest, 3);
        self::assertIsArray($receipt);
        self::assertSame('2027-01-legacy-39cf0ef4', $receipt['hashProfile']);
        $request = $http->recorded()[0][0];
        self::assertSame(['opaqueDigest' => $digest, 'query' => 'verifyLegacyReceipt'], $request->data());
        self::assertFalse($request->hasHeader('Idempotency-Key'));
        try {
            $transport->request('receivable-commands', 'seller:A', 3, [
                'specHash' => 'sha256:1795bcd7665d30de73b9591f42dd016f163f29e57a017072ad3829e4516fb8de',
            ], 'new-command');
            self::fail('Expected verify-only conflict.');
        } catch (ProblemException $problem) {
            self::assertSame(409, $problem->status);
            self::assertSame('legacy_profile_verify_only', $problem->problemCode);
        }
    }
}
