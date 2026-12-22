<?php

declare(strict_types=1);

use Accredify\JsonCanonicalize\JCS;
use Billium\Laravel\Host\Driver;
use Billium\Laravel\Host\Endpoint;
use Billium\Laravel\Wire\JsonObject;
use Billium\Laravel\Wire\SignatureKeys;
use Illuminate\Config\Repository;
use Illuminate\Container\Container;
use Illuminate\Http\Request;
use PHPUnit\Framework\TestCase;

final class HostSpiTest extends TestCase
{
    public function testSignedCallDispatchesToTheFrozenBinding(): void
    {
        $rustSeed = str_repeat('23', SODIUM_CRYPTO_SIGN_SEEDBYTES);
        $hostSeed = str_repeat('18', SODIUM_CRYPTO_SIGN_SEEDBYTES);
        $rustKey = self::publicKey($rustSeed);
        $hostKey = self::publicKey($hostSeed);
        $rust = new SignatureKeys('rust', $rustSeed, 'host', $hostKey, 'response');

        $container = new Container;
        $selected = new class implements Driver
        {
            /** @var list<array{string, string, string|null}> */
            public array $calls = [];

            public function invoke(string $operation, JsonObject $input, ?string $idempotencyKey): string
            {
                $this->calls[] = [$operation, $input->string('attemptRef'), $idempotencyKey];
                return 'confirmed';
            }
        };
        $container->instance('payments-v1', $selected);
        $scope = ['tenantRef' => 'tenant', 'installationRef' => 'inst', 'sellerRef' => 'seller', 'environment' => 'test'];
        $config = new Repository(['billium' => [
            'tenant_id' => 'tenant', 'installation_ref' => 'inst', 'seller_ref' => 'seller', 'environment' => 'test',
            'server_kid' => 'rust', 'server_public_key' => $rustKey,
            'spi' => [
                'namespace' => 'checkout', 'kid' => 'host', 'seed' => $hostSeed,
                'bindings' => ['v1' => ['payment.find' => 'payments-v1']],
            ],
        ]]);
        $endpoint = new Endpoint($config, $container);
        $body = (new JCS)->canonicalizeValue([
            'schema' => 'billium.host.spi.request.v1', 'nonce' => str_repeat('a', 32),
            'expiresAt' => (new DateTimeImmutable('+15 seconds', new DateTimeZone('UTC')))->format('Y-m-d\TH:i:s.u\Z'),
            'scope' => $scope, 'namespace' => 'checkout', 'operation' => 'payment.find', 'binding' => 'v1',
            'idempotencyKey' => 'att_01J00000000000000000000001',
            'input' => ['attemptRef' => 'att_01J00000000000000000000001'],
        ]);
        $request = Request::create('/billium/host-spi/v1', 'POST', server: [
            'CONTENT_TYPE' => 'application/json',
            'HTTP_X_AXIOMA_WIRE_SIGNATURE' => $rust->sign($body),
            'HTTP_IDEMPOTENCY_KEY' => 'att_01J00000000000000000000001',
        ], content: $body);
        $reply = $endpoint($request);
        self::assertSame(200, $reply->getStatusCode());
        $content = $reply->getContent();
        self::assertIsString($content);
        $document = $rust->verify($content, $reply->headers->all(SignatureKeys::HEADER));
        self::assertSame(str_repeat('a', 32), $document->string('nonce'));
        self::assertSame('confirmed', $document->string('result'));
        self::assertSame([['payment.find', 'att_01J00000000000000000000001', 'att_01J00000000000000000000001']], $selected->calls);

        foreach (['document.deleteOrphan', 'collection.notify'] as $operation) {
            $config->set('billium.spi.bindings', ['v1' => [$operation => 'payments-v1']]);
            foreach ([null, 'effect-key'] as $key) {
                $effectBody = (new JCS)->canonicalizeValue([
                    'schema' => 'billium.host.spi.request.v1', 'nonce' => str_repeat('b', 32),
                    'expiresAt' => (new DateTimeImmutable('+15 seconds', new DateTimeZone('UTC')))->format('Y-m-d\TH:i:s.u\Z'),
                    'scope' => $scope, 'namespace' => 'checkout', 'operation' => $operation, 'binding' => 'v1',
                    'idempotencyKey' => $key, 'input' => ['attemptRef' => 'effect-ref'],
                ]);
                $effectRequest = Request::create('/billium/host-spi/v1', 'POST', server: [
                    'CONTENT_TYPE' => 'application/json', 'HTTP_X_AXIOMA_WIRE_SIGNATURE' => $rust->sign($effectBody),
                ], content: $effectBody);
                if ($key !== null) {
                    $effectRequest->headers->set('Idempotency-Key', $key);
                }
                self::assertSame($key === null ? 403 : 200, $endpoint($effectRequest)->getStatusCode());
                if ($key !== null) {
                    self::assertSame([$operation, 'effect-ref', $key], $selected->calls[array_key_last($selected->calls)]);
                    $effectRequest->headers->set('Idempotency-Key', 'different-key');
                    self::assertSame(403, $endpoint($effectRequest)->getStatusCode());
                }
            }
        }
        self::assertCount(3, $selected->calls);
        $config->set('billium.spi.bindings', ['v1' => ['payment.find' => 'payments-v1']]);

        $nextSeed = str_repeat('24', SODIUM_CRYPTO_SIGN_SEEDBYTES);
        $config->set('billium.server_kid', 'successor');
        $config->set('billium.server_public_key', self::publicKey($nextSeed));
        self::assertSame(403, $endpoint($request)->getStatusCode());

        $next = new SignatureKeys('successor', $nextSeed, 'host', $hostKey, 'response');
        $request->headers->set(SignatureKeys::HEADER, $next->sign($body));
        self::assertSame(200, $endpoint($request)->getStatusCode());
        $config->set('billium.tenant_id', 'other');
        self::assertSame(403, $endpoint($request)->getStatusCode());
        $config->set('billium.tenant_id', 'tenant');
        $config->set('billium.spi.bindings', []);
        self::assertSame(404, $endpoint($request)->getStatusCode());
        self::assertCount(4, $selected->calls);
    }

    private static function publicKey(string $seed): string
    {
        $bytes = sodium_hex2bin($seed);
        if ($bytes === '') {
            throw new InvalidArgumentException('Expected an Ed25519 fixture seed.');
        }
        return sodium_bin2hex(sodium_crypto_sign_publickey(sodium_crypto_sign_seed_keypair($bytes)));
    }
}
