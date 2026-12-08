<?php

declare(strict_types=1);

namespace Billium\Rating\Tests\Feature;

use Billium\Contracts\Contracts\Codec;
use Billium\Contracts\Data\Envelope;
use Billium\Contracts\Data\Envelopes\MetricVersion;
use Billium\Contracts\Data\Envelopes\PriceVersion;
use Billium\Contracts\Data\Envelopes\UsageFactV2;
use Billium\Core\Database\BilliumSchema;
use Billium\Core\Tests\Integration\Support\WirePriceVersionMapper;
use Billium\Core\Tests\Support\FixtureValues;
use Billium\Rating\Contracts\RatingPreparer;
use Billium\Rating\Data\Rating\PreparedRating;
use Billium\Rating\Data\Rating\PrepareRating;
use Billium\Rating\Enums\BookingOutcome;
use Billium\Rating\Internal\Storage\DatabasePriceVersionStore;
use Billium\Rating\Tests\RatingTestCase;
use Billium\Usage\Data\FreezeAggregate;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\Attributes\Group;

#[Group('pg')]
final class CreditUnitRatingTest extends RatingTestCase
{
    public static function prices(): array
    {
        return [['price-credit-per-1'], ['price-credit-tiered']];
    }

    #[DataProvider('prices')]
    public function test_scale_four_credit_fact_books_exact_kopeks(string $priceRef): void
    {
        $metric = self::vector('usage/metric-credit');
        $fact = self::vector('usage/usage-fact-credit-scale4');
        $price = self::vector('rating/'.$priceRef);
        self::assertInstanceOf(MetricVersion::class, $metric);
        self::assertInstanceOf(UsageFactV2::class, $fact);
        self::assertInstanceOf(PriceVersion::class, $price);
        $this->usage()->registerMetric($metric);
        $this->usage()->submitUsageFact($fact);
        $this->owner()->table(BilliumSchema::qualify('billium_usage_aggregation_policy'))->insert([
            'seller_ref' => $metric->sellerRef, 'environment' => 'test', 'metric_ref' => $metric->metricRef,
            'metric_version' => $metric->metricVersion, 'metric_definition_digest' => $metric->digest,
            'semantics' => 'additive', 'algorithm_id' => 'additive_sum', 'algorithm_version' => 1,
            'missing_initial' => 'refuse', 'carry_forward' => false, 'quantity_scale' => 4, 'rounding_mode' => 'half_up',
            'allow_negative' => false, 'finality_contract_ref' => 'source-finality', 'finality_contract_version' => 1,
            'cross_source_identity_policy' => 'shared',
        ]);
        $snapshot = $this->aggregation()->freeze(new FreezeAggregate($this->window($metric), commandKey: 'freeze-credit'));
        $snapshotRef = FixtureValues::text($snapshot->body()['snapshotRef']);
        self::assertSame('125.5000', $this->queries()->snapshot($snapshotRef)['quantity']);

        $mapped = (new WirePriceVersionMapper)->map($price, $priceRef, 1);
        $this->application()->make(DatabasePriceVersionStore::class)->publishWithWireEvidence(
            $mapped['price'], 'publish-credit', $mapped['wireDigest'], $mapped['billableStream'],
        );
        $this->tax->rate = '0';
        $inputs = $this->request();
        $prepared = $this->application()->make(RatingPreparer::class)->prepare(new PrepareRating(
            $this->occurrenceRef, $inputs->billingAccountRef, $inputs->attribution, $inputs->agreementRevision,
            $inputs->occurrenceInputsDigest, 'credit-source', [['componentRef' => 'component-1', 'snapshotRef' => $snapshotRef,
                'priceRef' => $priceRef, 'priceVersion' => 1]],
        ));
        self::assertInstanceOf(PreparedRating::class, $prepared);
        $receipt = $this->book($prepared);
        self::assertSame(BookingOutcome::Booked, $receipt->outcome);
        self::assertSame('12550', $receipt->grossMinor);
        self::assertSame(12550, $this->owner()->table(BilliumSchema::qualify('billium_obligation'))
            ->where('obligation_ref', $receipt->obligationRef)->where('currency', 'RUB')->value('amount_due_minor'));
    }

    private static function vector(string $name): Envelope
    {
        $path = dirname(__DIR__, 6).'/fixtures/vectors/revisions/2027-01/'.$name.'.json';
        $vector = json_decode((string) file_get_contents($path), true, 64, JSON_THROW_ON_ERROR);

        return Codec::forRevision('2027-01')->decode($vector['script'][0]['args']['json_text']);
    }
}
