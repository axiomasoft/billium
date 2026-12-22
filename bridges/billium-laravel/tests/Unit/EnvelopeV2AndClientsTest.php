<?php

declare(strict_types=1);

use Accredify\JsonCanonicalize\JCS;
use Billium\Laravel\EnvelopeV2Signer;
use Billium\Laravel\ReceivablesClient;
use Billium\Laravel\Wire\SignatureKeys;
use Billium\Laravel\Wire\SignedTransport;
use Illuminate\Http\Client\Factory;
use PHPUnit\Framework\TestCase;

final class EnvelopeV2AndClientsTest extends TestCase
{
    public function testAllClientsTakePerCallScope(): void
    {
        foreach ([
            'Receivables', 'Commercial', 'Usage', 'Documents', 'ExecutionTask',
            'Collection', 'EventFeed', 'ReceiptRecovery',
        ] as $name) {
            $client = new ReflectionClass('Billium\\Laravel\\'.$name.'Client');
            self::assertTrue($client->isReadOnly());
            self::assertFalse($client->hasProperty('sellerRef'));
            foreach ($client->getMethods(ReflectionMethod::IS_PUBLIC) as $method) {
                if (!$method->isConstructor()) {
                    $params = array_map(static fn (ReflectionParameter $param) => $param->getName(), $method->getParameters());
                    self::assertContains('sellerRef', $params);
                    self::assertContains('authorityEpoch', $params);
                    foreach ($method->getParameters() as $parameter) {
                        if ($parameter->getName() === 'authorityEpoch') {
                            self::assertFalse($parameter->isOptional());
                            self::assertFalse($parameter->allowsNull());
                        }
                    }
                }
            }
        }
    }

    public function testRustVerifiedSignature(): void
    {
        $keys = new SignatureKeys('host', str_repeat('0b', 32), 'server', str_repeat('00', 32), 'response');
        $signer = new EnvelopeV2Signer($keys, 'host', 'tenant', 'inst', 'test');
        $headers = $signer->headers(
            'seller:one', 7, 'POST', '/billium/v1/sellers/seller%3Aone/receivable-commands',
            '{}', 'c1', 'cause', 1800000000, '0123456789abcdef',
        );
        self::assertSame(
            'ed25519;kid=host;sig=ln-sI-Aq0IBSOt5RfQl4vR1C15jVaAG_N8HkZXmb5Wcpb5E8gaAnaB5s3XMpdYOTyovAagZ-yLuUDcsPYcN0Dw',
            $headers[SignatureKeys::HEADER],
        );
        $this->expectException(InvalidArgumentException::class);
        $signer->headers(
            'seller:two', 7, 'POST', '/billium/v1/sellers/seller%3Aone/receivable-commands',
            '{}', 'c1', 'cause', 1800000000, '0123456789abcdef',
        );
    }

    public function testScopedCallsAndMutualTls(): void
    {
        $http = new Factory();
        $server = sodium_crypto_sign_seed_keypair(str_repeat("\x22", 32));
        $client = new ReceivablesClient(new SignedTransport(
            $http, 'https://billing.internal', 'host', str_repeat('0b', 32),
            'server', bin2hex(sodium_crypto_sign_publickey($server)), [
                'tenant' => 'tenant', 'installation_ref' => 'inst', 'environment' => 'test',
                'ca_pem' => 'ca.pem', 'client_cert_pem' => 'client.pem', 'client_key_pem' => 'key.pem',
            ],
        ));
        $nonces = [];
        $http->fake(function ($request, $options) use ($server, &$nonces) {
            self::assertSame('ca.pem', $options['verify']);
            self::assertSame('client.pem', $options['cert']);
            self::assertSame('key.pem', $options['ssl_key']);
            self::assertFalse($options['allow_redirects']);
            $raw = $request->header('X-Billium-Envelope')[0];
            $envelope = json_decode($raw, true, flags: JSON_THROW_ON_ERROR);
            $school = count($nonces) === 0 ? 'A' : 'B';
            $seller = 'seller:school:'.$school;
            self::assertSame($seller, $envelope['seller_ref']);
            self::assertSame($school === 'A' ? 7 : 9, $envelope['authority_epoch']);
            self::assertSame('cause-'.$school, $envelope['causation_ref']);
            self::assertSame('key-'.$school, $envelope['command_key']);
            self::assertSame('sha256:'.hash('sha256', $request->body()), $envelope['body_sha256']);
            self::assertSame('/billium/v1/sellers/'.rawurlencode($seller).'/receivable-commands', $envelope['path']);
            self::assertSame('https://billing.internal'.$envelope['path'], $request->url());
            self::assertSame('issueInvoiceForObligation', $request['command']['operation']);
            $nonces[] = $envelope['nonce'];
            $response = (new JCS)->canonicalizeValue(['seller_ref' => $seller, 'journal_seq' => '1', 'receipt' => ['ok' => true]]);
            $sig = sodium_crypto_sign_detached($response, sodium_crypto_sign_secretkey($server));

            return Factory::response($response, 200, [
                'Content-Type' => 'application/json',
                SignatureKeys::HEADER => 'ed25519;kid=server;sig='.sodium_bin2base64($sig, SODIUM_BASE64_VARIANT_URLSAFE_NO_PADDING),
            ]);
        })->preventStrayRequests();
        foreach (['A' => 7, 'B' => 9] as $school => $epoch) {
            $result = $client->issueInvoiceForObligation('seller:school:'.$school, $epoch, 'key-'.$school, 'cause-'.$school, []);
            self::assertTrue($result['receipt']['ok']);
        }
        self::assertCount(2, array_unique($nonces));
    }

    public function testInlinePemUsesCurlBlobsWithVerificationEnabled(): void
    {
        $http = new Factory();
        $keys = new SignatureKeys('server', str_repeat('22', 32), 'host', str_repeat('00', 32), 'request');
        $pair = sodium_crypto_sign_seed_keypair(str_repeat("\x22", 32));
        $ca = '-----BEGIN CERTIFICATE-----CA';
        $cert = '-----BEGIN CERTIFICATE-----client';
        $key = '-----BEGIN PRIVATE KEY-----client';
        $transport = new SignedTransport(
            $http, 'https://billing.internal', 'host', str_repeat('0b', 32), 'server',
            bin2hex(sodium_crypto_sign_publickey($pair)),
            ['ca_pem' => $ca, 'client_cert_pem' => $cert, 'client_key_pem' => $key,
                'tenant' => 'tenant', 'installation_ref' => 'inst', 'seller_ref' => 'test', 'environment' => 'test'],
        );
        $http->fake(function ($request, $options) use ($ca, $cert, $key, $keys) {
            self::assertTrue($options['verify']);
            self::assertSame($ca, $options['curl'][CURLOPT_CAINFO_BLOB]);
            self::assertSame($cert, $options['curl'][CURLOPT_SSLCERT_BLOB]);
            self::assertSame($key, $options['curl'][CURLOPT_SSLKEY_BLOB]);

            return Factory::response('{}', 200, [
                'Content-Type' => 'application/json', SignatureKeys::HEADER => $keys->sign('{}'),
            ]);
        })->preventStrayRequests();
        self::assertSame(200, $transport->post('/billium/v1/sellers/test/queries', '{}')[0]);
    }

    public function testRejectsPlainHttpOutsideLoopback(): void
    {
        $this->expectException(InvalidArgumentException::class);
        new SignedTransport(new Factory(), 'http://billing.internal', 'host', str_repeat('00', 32), 'server', str_repeat('00', 32));
    }
}
