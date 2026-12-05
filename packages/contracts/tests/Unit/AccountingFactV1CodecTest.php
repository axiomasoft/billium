<?php

declare(strict_types=1);

use Billium\Contracts\Contracts\Codec;
use Billium\Contracts\Data\Envelopes\AccountingFactV1;
use Billium\Contracts\Enums\ProblemCode;
use Billium\Contracts\Exceptions\ProblemException;

function accountingFactExamples(): array
{
    $path = __DIR__.'/../../../../specs/versions/0.2.0/examples/accounting/fact_v1_examples.json';
    $decoded = json_decode((string) file_get_contents($path), true, 512, JSON_THROW_ON_ERROR);
    assert(is_array($decoded));

    return $decoded;
}

function accountingDecodeRefusal(Codec $codec, array $payload): ProblemCode
{
    try {
        $codec->decode(json_encode($payload, JSON_THROW_ON_ERROR));
    } catch (ProblemException $exception) {
        return $exception->problem;
    }

    throw new LogicException('expected a ProblemException');
}

it('decodes all 10 AccountingFactV1 examples in 2026-12 and 2027-01', function (): void {
    $examples = accountingFactExamples();
    expect($examples)->toHaveCount(10);

    foreach ([Codec::forRevision('2026-12'), new Codec] as $codec) {
        foreach ($examples as $example) {
            $decoded = $codec->decode(json_encode($example, JSON_THROW_ON_ERROR));
            expect($decoded)->toBeInstanceOf(AccountingFactV1::class);
        }
    }
});

it('rejects refund.succeeded and credit_note.issued without originalFactRef', function (): void {
    $codec = new Codec;
    $examples = accountingFactExamples();

    foreach (['credit_note.issued', 'refund.succeeded'] as $factType) {
        $base = array_values(array_filter($examples, static fn (array $e): bool => $e['factType'] === $factType))[0];

        $withNull = $base;
        $withNull['originalFactRef'] = null;
        $withNull['digest'] = $codec->digest($withNull);
        expect(accountingDecodeRefusal($codec, $withNull))->toBe(ProblemCode::ValidationInvalid);

        $withMissing = $base;
        unset($withMissing['originalFactRef']);
        $withMissing['digest'] = $codec->digest($withMissing);
        expect(accountingDecodeRefusal($codec, $withMissing))->toBe(ProblemCode::ValidationInvalid);
    }
});

it('accepts Vector 009 redelivery with equivalent money 146400.0 and rejects sub-minor remainders', function (): void {
    $codec = new Codec;
    $redelivered = [
        'schema' => 'billium.accounting.fact.v1',
        'specRevision' => '2027-01',
        'cursorSeq' => '99012',
        'sourceFactRef' => 'sha256:2ff95b1dbbcece1a2d74848e877115ef17993c141f3100dcfa655be45e0f5426',
        'installationRef' => 'inst_axioma_cloud_ru1',
        'environment' => 'prod',
        'sellerRef' => 'seller_axioma_ooo',
        'buyerPartyRef' => 'party_01963a80_7c10_7000_8000_aabbccddeeff',
        'billiumLegalDocId' => '9007199254741299',
        'contractRef' => 'contract_saas_2026_0042',
        'factType' => 'invoice.issued',
        'aggregateRef' => 'inv_01JEF955K6L7M8N9P0Q1R2S3T4',
        'originalFactRef' => null,
        'advancePaymentRefs' => [],
        'revision' => 1,
        'economicDate' => '2026-01-01',
        'occurredAt' => '2026-01-01T08:00:00.000Z',
        'money' => ['amount' => '146400.0', 'currency' => 'RUB'],
        'settlementChannel' => 'none',
        'revenueRecognitionPolicy' => 'UPFRONT_ACT_DEFERRED_98_01',
        'servicePeriod' => ['startDate' => '2026-01-01', 'endDate' => '2026-12-31'],
        'taxContext' => ['taxabilityClass' => 'STANDARD_TAXABLE', 'priceIncludesVat' => true],
    ];
    $redelivered['digest'] = $codec->digest($redelivered);

    expect($redelivered['digest'])->toBe('sha256:db03963d5f8f3c370a21b2e24c3dfaf0a0ec2955fbad6945b6ee32275917394f');

    $decoded = $codec->decode(json_encode($redelivered, JSON_THROW_ON_ERROR));
    expect($decoded)->toBeInstanceOf(AccountingFactV1::class)
        ->and($decoded->money->minor)->toBe(14640000);

    $subMinor = $redelivered;
    $subMinor['money'] = ['amount' => '146400.001', 'currency' => 'RUB'];
    $subMinor['digest'] = $codec->digest($subMinor);
    expect(accountingDecodeRefusal($codec, $subMinor))->toBe(ProblemCode::MoneyScaleInvalid);

    $subMinorJpy = $redelivered;
    $subMinorJpy['money'] = ['amount' => '10.5', 'currency' => 'JPY'];
    $subMinorJpy['digest'] = $codec->digest($subMinorJpy);
    expect(accountingDecodeRefusal($codec, $subMinorJpy))->toBe(ProblemCode::MoneyScaleInvalid);
});

it('rejects impossible calendar dates, invalid UTC timestamps, and spoofed sourceFactRef', function (): void {
    $codec = new Codec;
    $examples = accountingFactExamples();
    $base = $examples[0];

    $badDate = $base;
    $badDate['economicDate'] = '2026-02-31';
    $badDate['digest'] = $codec->digest($badDate);
    expect(accountingDecodeRefusal($codec, $badDate))->toBe(ProblemCode::ValidationInvalid);

    $badTs = $base;
    $badTs['occurredAt'] = '2026-99-31T99:99:99Z';
    $badTs['digest'] = $codec->digest($badTs);
    expect(accountingDecodeRefusal($codec, $badTs))->toBe(ProblemCode::ValidationInvalid);

    $badLeap = $base;
    $badLeap['occurredAt'] = '2026-02-29T10:00:00Z';
    $badLeap['digest'] = $codec->digest($badLeap);
    expect(accountingDecodeRefusal($codec, $badLeap))->toBe(ProblemCode::ValidationInvalid);

    $badPeriod = $base;
    $badPeriod['servicePeriod'] = ['startDate' => '2026-04-31', 'endDate' => '2026-05-01'];
    $badPeriod['digest'] = $codec->digest($badPeriod);
    expect(accountingDecodeRefusal($codec, $badPeriod))->toBe(ProblemCode::ValidationInvalid);

    $invoice = array_values(array_filter($examples, static fn (array $e): bool => $e['factType'] === 'invoice.issued'))[0];
    $invoice['settledAdvanceRefs'][0]['docDate'] = '2026-02-30';
    $invoice['digest'] = $codec->digest($invoice);
    expect(accountingDecodeRefusal($codec, $invoice))->toBe(ProblemCode::ValidationInvalid);

    $spoofedRef = $base;
    $spoofedRef['sourceFactRef'] = 'sha256:'.str_repeat('0', 64);
    $spoofedRef['digest'] = $codec->digest($spoofedRef);
    expect(accountingDecodeRefusal($codec, $spoofedRef))->toBe(ProblemCode::ValidationInvalid);
});
