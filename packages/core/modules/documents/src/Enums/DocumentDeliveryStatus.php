<?php

declare(strict_types=1);

namespace Billium\Documents\Enums;

use Packman\Attributes\Api;

#[Api(since: '1.0')]
enum DocumentDeliveryStatus: string
{
    case Queued = 'queued';
    case Sent = 'sent';
    case Delivered = 'delivered';
    case Signed = 'signed';
    case Rejected = 'rejected';
    case Failed = 'failed';

    public function canAdvanceTo(self $next): bool
    {
        return match ($this) {
            self::Queued => in_array($next, [self::Sent, self::Failed], true),
            self::Sent => in_array($next, [self::Delivered, self::Failed], true),
            self::Delivered => in_array($next, [self::Signed, self::Rejected, self::Failed], true),
            default => false,
        };
    }

    public function alreadyPassed(self $next): bool
    {
        return $next === $this || match ($this) {
            self::Queued => false,
            self::Sent => $next === self::Queued,
            self::Delivered => in_array($next, [self::Queued, self::Sent], true),
            self::Signed, self::Rejected, self::Failed => in_array($next, [self::Queued, self::Sent, self::Delivered], true),
        };
    }
}
