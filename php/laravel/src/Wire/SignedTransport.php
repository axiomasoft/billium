<?php

declare(strict_types=1);

namespace Billium\Laravel\Wire;

use Accredify\JsonCanonicalize\JCS;
use Billium\Laravel\EnvelopeV2Signer;
use Billium\Laravel\ProblemException;
use Illuminate\Http\Client\Factory;
use InvalidArgumentException;
use SensitiveParameter;
use UnexpectedValueException;

/** @internal */
final readonly class SignedTransport
{
    private SignatureKeys $keys;
    private EnvelopeV2Signer $signer;
    /** @var array<string, mixed> */
    private array $options;

    /** @param array<string, mixed> $config */
    public function __construct(
        private Factory $http,
        private string $origin,
        string $clientKid,
        #[SensitiveParameter] string $clientSeedHex,
        string $serverKid,
        string $serverKeyHex,
        #[SensitiveParameter] private array $config = [],
    ) {
        $url = parse_url($origin);
        // Signatures protect integrity only, so billing data needs TLS off the host.
        // Plain HTTP stays limited to loopback, matching the Rust host SPI rule.
        $loopback = in_array($url['host'] ?? null, ['127.0.0.1', 'localhost', '[::1]'], true);
        if (!is_array($url) || !(($url['scheme'] ?? null) === 'https' || (($url['scheme'] ?? null) === 'http' && $loopback))
            || !isset($url['host']) || !in_array($url['path'] ?? '', ['', '/'], true)
            || array_intersect(['user', 'pass', 'query', 'fragment'], array_keys($url)) !== []) {
            throw new InvalidArgumentException('Expected a Billium HTTP origin.');
        }
        $this->keys = new SignatureKeys($clientKid, $clientSeedHex, $serverKid, $serverKeyHex, 'response');
        $this->signer = new EnvelopeV2Signer(
            $this->keys, $clientKid, $config['tenant'] ?? '', $config['installation_ref'] ?? '', $config['environment'] ?? '',
        );
        $options = ['verify' => true];
        if (isset($config['client_cert_pem']) !== isset($config['client_key_pem'])) {
            throw new InvalidArgumentException('Billium client certificate and key must be supplied together.');
        }
        foreach (['ca_pem' => 'verify', 'client_cert_pem' => 'cert', 'client_key_pem' => 'ssl_key'] as $name => $option) {
            $pem = $config[$name] ?? null;
            if ($pem === null) {
                continue;
            }
            if (!is_string($pem) || trim($pem) === '' || $url['scheme'] !== 'https') {
                throw new InvalidArgumentException('Billium TLS configuration requires HTTPS and valid PEM files.');
            }
            if (str_starts_with(ltrim($pem), '-----BEGIN ')) {
                $curl = ['verify' => CURLOPT_CAINFO_BLOB, 'cert' => CURLOPT_SSLCERT_BLOB, 'ssl_key' => CURLOPT_SSLKEY_BLOB];
                $options['curl'][$curl[$option]] = $pem;
            } else {
                $options[$option] = $pem;
            }
        }
        $this->options = $options;
    }

    /**
     * @param array<string, mixed>|list<array<string, mixed>> $input
     * @return array<string, mixed>
     */
    public function command(
        string $action, string $sellerRef, int $authorityEpoch, string $commandKey,
        ?string $causationRef, string $operation, array $input,
    ): array {
        return $this->request($action, $sellerRef, $authorityEpoch, [
            'commandKey' => $commandKey,
            'command' => ['operation' => $operation, 'input' => $input === [] ? (object) [] : $input],
        ], $commandKey, $causationRef);
    }

    /**
     * @param array<string, mixed> $payload
     * @return array<string, mixed>
     */
    public function request(
        string $action, string $sellerRef, int $authorityEpoch, array $payload,
        ?string $commandKey = null, ?string $causationRef = null,
    ): array {
        $path = '/billium/v1/sellers/'.rawurlencode($sellerRef).'/'.$action;
        $bytes = (new JCS)->canonicalizeValue($payload);
        $headers = $this->signer->headers(
            $sellerRef, $authorityEpoch, 'POST', $path, $bytes, $commandKey, $causationRef,
            time(), bin2hex(random_bytes(16)),
        );
        [, $response] = $this->send($path, $bytes, $commandKey, $headers);
        $response->expect('seller_ref', $sellerRef);

        return json_decode(json_encode($response->fields(), JSON_THROW_ON_ERROR), true, flags: JSON_THROW_ON_ERROR);
    }

    /** @return array{int, JsonObject} */
    public function post(string $path, string $canonical, ?string $commandKey = null): array
    {
        foreach (['tenant', 'installation_ref', 'seller_ref', 'environment'] as $name) {
            if (!is_string($this->config[$name] ?? null) || $this->config[$name] === '') {
                throw new InvalidArgumentException("Missing Billium scope field {$name}.");
            }
        }
        $headers['X-Billium-Nonce'] = bin2hex(random_bytes(16));
        $headers['X-Billium-Expires-At'] = gmdate('Y-m-d\TH:i:s\Z', time() + 30);
        $message = (new JCS)->canonicalizeValue([
            'schema' => 'billium.http.request.v1',
            'tenantRef' => $this->config['tenant'],
            'installationRef' => $this->config['installation_ref'],
            'sellerRef' => $this->config['seller_ref'],
            'environment' => $this->config['environment'],
            'method' => 'POST', 'target' => $path, 'idempotencyKey' => $commandKey,
            'requestSha256' => 'sha256:'.hash('sha256', $canonical),
            'expiresAt' => $headers['X-Billium-Expires-At'], 'nonce' => $headers['X-Billium-Nonce'],
        ]);
        $headers[SignatureKeys::HEADER] = $this->keys->sign($message);

        return $this->send($path, $canonical, $commandKey, $headers);
    }

    /**
     * @param array<string, string> $headers
     * @return array{int, JsonObject}
     */
    private function send(string $path, string $canonical, ?string $commandKey, array $headers): array
    {
        $request = $this->http
            ->withOptions($this->options)
            ->withoutRedirecting()
            ->connectTimeout(2)
            ->timeout(3)
            ->accept('application/json, application/problem+json')
            ->withHeaders($headers)
            ->withBody($canonical, 'application/json');
        if ($commandKey !== null) {
            if (preg_match('/\A[\x21-\x7e]{1,200}\z/', $commandKey) !== 1) {
                throw new InvalidArgumentException('Expected an HTTP-safe Billium command key.');
            }
            $request->withHeader('Idempotency-Key', $commandKey);
        }
        $response = $request->post(rtrim($this->origin, '/').$path);

        $bytes = $response->body();
        $document = $this->keys->verify($bytes, $response->toPsrResponse()->getHeader(SignatureKeys::HEADER));
        $status = $response->status();
        $mediaType = strtolower(trim(explode(';', $response->header('Content-Type'), 2)[0]));
        if ($response->failed() && $mediaType === 'application/problem+json' && $document->integer('status') === $status) {
            if (isset($headers['X-Billium-Envelope'])) {
                $document = JsonObject::fromCanonicalJson((new JCS)->canonicalizeValue(
                    $document->fields() + ['retryable' => false, 'sameKey' => false],
                ));
            }
            throw new ProblemException($status, $document);
        }
        if (!$response->successful() || $mediaType !== 'application/json') {
            throw new UnexpectedValueException('Unexpected Billium HTTP response.');
        }

        return [$status, $document];
    }
}
