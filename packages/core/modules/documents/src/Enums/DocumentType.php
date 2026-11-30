<?php

declare(strict_types=1);

namespace Billium\Documents\Enums;

use Packman\Attributes\Api;

#[Api(since: '1.0')]
enum DocumentType: string
{
    case Invoice = 'invoice';
    case CreditNote = 'credit_note';
    case Correction = 'correction';
    case Act = 'act';
    case UniversalTransfer = 'upd';

    public function isClosing(): bool
    {
        return $this === self::Act || $this === self::UniversalTransfer;
    }
}
