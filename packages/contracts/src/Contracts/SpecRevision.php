<?php

declare(strict_types=1);

namespace Billium\Contracts\Contracts;

use Packman\Attributes\Api;

/**
 * Wire revision identities. The 2027-01 digest covers the JCS object containing the packaged envelopes and schemas.
 */
#[Api(since: '1.0')]
final class SpecRevision
{
    public const string CURRENT = '2027-01';

    /** @var list<string> */
    public const array SUPPORTED = ['2026-10', '2026-12', '2027-01'];

    /** @var array<string, string> */
    public const array HASHES = [
        '2026-10' => 'sha256:224975f07c97b8793498f4aec142bdd4aa2be29c3bded382853d0b7fa845a0ad',
        '2026-12' => 'sha256:852f019a75f61652efc119060941dd71e1c67bfea3509aca47778bd5a48400a2',
        '2027-01' => 'sha256:1795bcd7665d30de73b9591f42dd016f163f29e57a017072ad3829e4516fb8de',
    ];
}
