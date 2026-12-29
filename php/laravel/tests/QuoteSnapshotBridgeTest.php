<?php

declare(strict_types=1);

use Accredify\JsonCanonicalize\JCS;
use Billium\Laravel\DraftQuote;
use Billium\Laravel\LedgerClient;
use Billium\Laravel\MinorMoney;
use Billium\Laravel\ProblemException;
use Billium\Laravel\QuoteLineInput;
use Billium\Laravel\Wire\SignedTransport;
use Illuminate\Http\Client\Factory;
use PHPUnit\Framework\TestCase;

final class QuoteSnapshotBridgeTest extends TestCase
{
    public function testDraftAcceptBookAndQuoteStaleDecodeThroughSignedTransport(): void
    {
        $digest = 'sha256:'.str_repeat('a', 64);
        $quoteId = 'qte_01J00000000000000000000001';
        $chargeId = 'chg_01J00000000000000000000002';
        $lines = [[
            'line_ref' => 'license-prof',
            'base_amount' => ['currency' => 'RUB', 'minor' => '1005'],
            'quantity' => '3',
            'numerator' => '1',
            'denominator' => '2',
            'rounding_mode' => 'HALF_EVEN',
            'amount' => ['currency' => 'RUB', 'minor' => '1508'],
            'tax_regime' => 'CATALOG_EXEMPT_A',
            'tax_exemption_basis' => 'CATALOG_BASIS_01',
            'revrec_policy' => 'POINT_IN_TIME',
        ]];
        $base = [
            'installationRef' => 'inst-q',
            'environment' => 'test',
            'sellerRef' => 'seller-q',
            'quote_id' => $quoteId,
            'billing_account_ref' => 'acct-1',
            'source_revision' => 'plan-rev-1',
            'currency' => 'RUB',
            'period_start' => '2026-12-01T00:00:00Z',
            'period_end' => '2027-01-01T00:00:00Z',
            'created_at' => '2026-12-01T00:00:00Z',
            'expires_at' => '2026-12-02T00:00:00Z',
            'lines' => $lines,
            'total_amount' => ['currency' => 'RUB', 'minor' => '1508'],
            'revision_digest' => $digest,
            'replayed' => false,
        ];

        $draftResp = $this->canonical([...$base, 'schema' => 'rating.quote.snapshot.v1', 'state' => 'DRAFT']);
        $staleResp = $this->canonical([
            'category' => 'quote',
            'code' => 'QUOTE_STALE',
            'receipt' => 'none',
            'retryable' => false,
            'sameKey' => false,
            'status' => 409,
            'title' => 'QUOTE_STALE',
        ]);
        $acceptResp = $this->canonical([
            ...$base,
            'schema' => 'rating.quote.snapshot.v1',
            'state' => 'ACCEPTED',
            'accepted_at' => '2026-12-01T00:01:00Z',
        ]);
        $bookResp = $this->canonical([
            ...$base,
            'schema' => 'rating.quote.booked.v1',
            'state' => 'BOOKED',
            'accepted_at' => '2026-12-01T00:01:00Z',
            'booked_at' => '2026-12-01T00:02:00Z',
            'charge_id' => $chargeId,
        ]);

        $http = new Factory();
        $http->fakeSequence()
            ->push($draftResp, 200, $this->signedHeaders($draftResp, 'application/json'))
            ->push($staleResp, 409, $this->signedHeaders($staleResp, 'application/problem+json'))
            ->push($acceptResp, 200, $this->signedHeaders($acceptResp, 'application/json'))
            ->push($bookResp, 200, $this->signedHeaders($bookResp, 'application/json'))
            ->push($bookResp, 200, $this->signedHeaders($bookResp, 'application/json'));

        $client = new LedgerClient($this->transport($http), 'inst-q', 'test', 'seller-q');
        $draft = $client->draftQuote('draft-1', new DraftQuote(
            'acct-1',
            'plan-rev-1',
            'RUB',
            '2026-12-01T00:00:00Z',
            '2027-01-01T00:00:00Z',
            [new QuoteLineInput(
                'license-prof',
                MinorMoney::of('1005', 'RUB'),
                '3',
                '1',
                '2',
                'HALF_EVEN',
                'CATALOG_EXEMPT_A',
                'POINT_IN_TIME',
                'CATALOG_BASIS_01',
            )],
        ));
        self::assertSame($quoteId, $draft->quoteId);
        self::assertSame('DRAFT', $draft->state);
        self::assertSame($digest, $draft->revisionDigest);
        self::assertSame('1508', $draft->lines[0]->amount->minor);
        self::assertSame('CATALOG_EXEMPT_A', $draft->lines[0]->taxRegime);
        self::assertSame('POINT_IN_TIME', $draft->lines[0]->revrecPolicy);

        try {
            $client->acceptQuote('acc-stale', $quoteId, 'sha256:'.str_repeat('0', 64));
            self::fail('Expected 409 QUOTE_STALE.');
        } catch (ProblemException $problem) {
            self::assertSame(409, $problem->status);
            self::assertSame('QUOTE_STALE', $problem->problemCode);
            self::assertFalse($problem->retryable);
        }

        $accepted = $client->acceptQuote('acc-ok', $quoteId, $digest, 'plan-rev-1');
        self::assertSame('ACCEPTED', $accepted->state);
        self::assertSame('2026-12-01T00:01:00Z', $accepted->acceptedAt);

        $booked = $client->bookQuote('book-1', $quoteId, $digest);
        self::assertSame('BOOKED', $booked->state);
        self::assertSame($chargeId, $booked->chargeId);
        self::assertSame('1508', $booked->totalAmount->minor);

        $bookedNoDigest = $client->bookQuote('book-2', $quoteId);
        self::assertSame($chargeId, $bookedNoDigest->chargeId);

        $http->assertSentCount(5);
        $recorded = $http->recorded();
        self::assertStringEndsWith('/billium/v1/sellers/seller-q/quotes/draft', $recorded[0][0]->url());
        self::assertStringEndsWith('/billium/v1/sellers/seller-q/quotes/'.$quoteId.'/accept', $recorded[1][0]->url());
        self::assertStringEndsWith('/billium/v1/sellers/seller-q/quotes/'.$quoteId.'/book', $recorded[3][0]->url());
        self::assertStringEndsWith('/billium/v1/sellers/seller-q/quotes/'.$quoteId.'/book', $recorded[4][0]->url());
        foreach ([0, 1, 2, 3, 4] as $index) {
            $req = $recorded[$index][0];
            $raw = $req->body();
            $decoded = json_decode($raw, true, 512, JSON_THROW_ON_ERROR);
            self::assertIsArray($decoded);
            if ($index !== 0) {
                self::assertSame($quoteId, $decoded['quote_id'] ?? null);
            }
            $frame = $this->canonical([
                'schema' => 'billium.http.request.v1', 'method' => 'POST',
                'tenantRef' => 'tenant', 'sellerRef' => 'seller-q', 'installationRef' => 'inst-q',
                'environment' => 'test', 'target' => parse_url($req->url(), PHP_URL_PATH),
                'idempotencyKey' => $req->header('Idempotency-Key')[0] ?? null,
                'nonce' => $req->header('X-Billium-Nonce')[0],
                'expiresAt' => $req->header('X-Billium-Expires-At')[0],
                'requestSha256' => 'sha256:'.hash('sha256', $raw),
            ]);
            $this->assertClientSignatureValid($frame, $req->header('X-Axioma-Wire-Signature')[0] ?? '');
        }
        $bookNoDigestPayload = json_decode($recorded[4][0]->body(), true, 512, JSON_THROW_ON_ERROR);
        self::assertIsArray($bookNoDigestPayload);
        self::assertArrayNotHasKey('revision_digest', $bookNoDigestPayload);
    }

    private function assertClientSignatureValid(string $body, string $header): void
    {
        self::assertMatchesRegularExpression('/\Aed25519;kid=client;sig=([A-Za-z0-9_-]+)\z/', $header);
        $sig = sodium_base642bin(substr($header, strlen('ed25519;kid=client;sig=')), SODIUM_BASE64_VARIANT_URLSAFE_NO_PADDING);
        if ($sig === '') {
            self::fail('Empty signature.');
        }
        $clientPub = sodium_crypto_sign_publickey(sodium_crypto_sign_seed_keypair(str_repeat("\x0b", SODIUM_CRYPTO_SIGN_SEEDBYTES)));
        self::assertTrue(sodium_crypto_sign_verify_detached($sig, $body, $clientPub));
    }

    /** @param array<string, mixed> $value */
    private function canonical(array $value): string
    {
        return (new JCS)->canonicalizeValue($value);
    }

    /** @return array<string, string> */
    private function signedHeaders(string $body, string $contentType): array
    {
        $signature = sodium_crypto_sign_detached($body, sodium_crypto_sign_secretkey($this->keypair()));

        return [
            'Content-Type' => $contentType,
            'X-Axioma-Wire-Signature' => 'ed25519;kid=server;sig='
                .sodium_bin2base64($signature, SODIUM_BASE64_VARIANT_URLSAFE_NO_PADDING),
        ];
    }

    private function transport(Factory $http): SignedTransport
    {
        return new SignedTransport(
            $http,
            'https://billium.test',
            'client',
            str_repeat('0b', SODIUM_CRYPTO_SIGN_SEEDBYTES),
            'server',
            sodium_bin2hex(sodium_crypto_sign_publickey($this->keypair())),
            ['tenant' => 'tenant', 'installation_ref' => 'inst-q', 'seller_ref' => 'seller-q', 'environment' => 'test'],
        );
    }

    /** @return non-empty-string */
    private function keypair(): string
    {
        return sodium_crypto_sign_seed_keypair(str_repeat("\x17", SODIUM_CRYPTO_SIGN_SEEDBYTES));
    }
}
