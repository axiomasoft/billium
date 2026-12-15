<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Accredify\JsonCanonicalize\JCS;
use Billium\Laravel\Wire\SignatureKeys;
use InvalidArgumentException;

final readonly class EnvelopeV2Signer
{
    public function __construct(
        private SignatureKeys $keys,
        private string $kid,
        private string $tenant,
        private string $installation,
        private string $environment,
    ) {}

    /** @return array<string,string> */
    public function headers(
        string $sellerRef,
        int $authorityEpoch,
        string $method,
        string $path,
        string $body,
        ?string $commandKey,
        ?string $causationRef,
        int $ts,
        string $nonce,
    ): array {
        foreach ([$this->tenant, $this->installation, $sellerRef, $commandKey, $causationRef] as $ref) {
            if ($ref !== null && ($ref === '' || mb_strlen($ref) > 128 || str_contains($ref, "\0"))) {
                throw new InvalidArgumentException('Invalid Billium envelope reference.');
            }
        }
        if (!preg_match('/\A[a-zA-Z0-9._:-]{1,128}\z/', $this->kid)
            || !preg_match('/\A[a-zA-Z0-9_-]{16,64}\z/', $nonce)
            || !in_array($method, ['GET', 'POST'], true)
            || !in_array($this->environment, ['dev', 'test', 'staging', 'production'], true)
            || $ts < 1700000000 || $ts > 4102444800
            || $authorityEpoch < 1 || $authorityEpoch > 9007199254740991
            || !preg_match('~\A/billium/v1/(?:sellers/([a-zA-Z0-9:%._-]+)/[a-z0-9/_-]+|admin/[a-z0-9/_-]+|capabilities(?:\.v2)?)\z~', $path, $parts)
            || (isset($parts[1]) && (rawurldecode($parts[1]) !== $sellerRef || in_array($sellerRef, ['.', '..'], true)))) {
            throw new InvalidArgumentException('Invalid Billium envelope.');
        }
        $canonical = (new JCS)->canonicalizeValue([
            'schema' => 'billium.request.envelope.v2', 'kid' => $this->kid,
            'ts' => $ts, 'nonce' => $nonce, 'method' => $method, 'path' => $path,
            'tenant' => $this->tenant, 'installation' => $this->installation,
            'environment' => $this->environment, 'seller_ref' => $sellerRef,
            'authority_epoch' => $authorityEpoch, 'command_key' => $commandKey,
            'causation_ref' => $causationRef, 'body_sha256' => 'sha256:'.hash('sha256', $body),
        ]);

        return ['X-Billium-Envelope' => $canonical, SignatureKeys::HEADER => $this->keys->sign($canonical)];
    }
}
