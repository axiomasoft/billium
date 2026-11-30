<?php

declare(strict_types=1);

namespace Billium\Documents\Contracts;

use Billium\Documents\Data\DocumentDeliveryTransition;
use Billium\Documents\Data\RecordDocumentDeliveryAttempt;
use Billium\Documents\Enums\DocumentDeliveryStatus;
use Packman\Attributes\Api;

#[Api(since: '1.0')]
interface TrackableDocumentDelivery
{
    public function recordAttempt(RecordDocumentDeliveryAttempt $attempt): DocumentDeliveryStatus;

    public function transition(DocumentDeliveryTransition $callback): DocumentDeliveryStatus;
}
