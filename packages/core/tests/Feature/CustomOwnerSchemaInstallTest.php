<?php

declare(strict_types=1);

namespace Billium\Core\Tests\Feature;

use Billium\Contracts\Data\Currency;
use Billium\Contracts\Data\Money;
use Billium\Core\BilliumCoreServiceProvider;
use Billium\Core\Contracts\Runtime\CallerContext;
use Billium\Core\Contracts\Runtime\FinancialSessionAdmission;
use Billium\Core\Database\OnlineDdl;
use Billium\Core\Tests\Support\FixedCallerContext;
use Billium\Core\Tests\Support\FixedSessionAdmission;
use Billium\Core\Tests\Support\SimulatedFinancialAuthorityEvidence;
use Billium\Core\Tests\Support\UsesFreshProfileDatabase;
use Billium\Core\Tests\TestEnvironment;
use Billium\Ledger\Contracts\Ledger;
use Billium\Ledger\Data\Invoices\CreateInvoice;
use Billium\Ledger\Data\Invoices\InvoiceLineInput;
use Billium\Ledger\Data\Obligations\RecordObligation;
use Billium\Ledger\Data\Runtime\BillingAccountScope;
use Billium\Platform\Contracts\Installation\Installation;
use Illuminate\Database\QueryException;
use Orchestra\Testbench\TestCase;
use PHPUnit\Framework\Attributes\Group;

#[Group('pg')]
final class CustomOwnerSchemaInstallTest extends TestCase
{
    use UsesFreshProfileDatabase {
        tearDown as private closeDatabase;
    }

    /** @var list<string> */
    private array $roles = [];

    protected function getPackageProviders($app): array
    {
        return [BilliumCoreServiceProvider::class];
    }

    protected function defineEnvironment($app): void
    {
        TestEnvironment::configure($app);
        $admin = TestEnvironment::pdo(owner: true);
        $admin->exec('CREATE EXTENSION IF NOT EXISTS btree_gist');
        $admin->exec('REVOKE ALL ON SCHEMA public FROM PUBLIC');
        $suffix = bin2hex(random_bytes(6));
        foreach (['billium_owner' => 'commerce_migrator', 'pgsql' => 'commerce_runtime'] as $connection => $prefix) {
            $role = $prefix.'_'.$suffix;
            $password = bin2hex(random_bytes(20));
            $admin->exec("CREATE ROLE {$role} LOGIN PASSWORD '{$password}'");
            $this->roles[] = $role;
            $app['config']->set("database.connections.{$connection}.username", $role);
            $app['config']->set("database.connections.{$connection}.password", $password);
            $app['config']->set("database.connections.{$connection}.search_path", 'commerce');
        }
        [$owner, $runtime] = $this->roles;
        $admin->exec("CREATE SCHEMA commerce AUTHORIZATION {$owner}");
        $admin->exec("GRANT USAGE ON SCHEMA commerce TO {$runtime}");
        $app['config']->set('billium.schema', 'commerce');
    }

    protected function tearDown(): void
    {
        try {
            $this->closeDatabase();
        } finally {
            if ($this->roles !== []) {
                $admin = TestEnvironment::pdo(owner: true);
                foreach ($this->roles as $role) {
                    $admin->exec("DROP ROLE {$role}");
                }
                $this->roles = [];
            }
        }
    }

    public function test_installation_financial_locks_grants_and_index_recovery_in_commerce(): void
    {
        $this->artisan('packman:schema:migrate', ['--scope' => 'central', '--database' => 'billium_owner',
            '--modules' => true, '--force' => true])->assertExitCode(0);
        $owner = $this->app['db']->connection('billium_owner');
        $runtime = $this->app['db']->connection('pgsql');
        self::assertSame($this->roles[0], $owner->scalar('SELECT current_user'));
        self::assertSame($this->roles[1], $runtime->scalar('SELECT current_user'));
        self::assertFalse($runtime->scalar("SELECT has_schema_privilege('public','USAGE')"));
        foreach (['pg_class' => ['relname', 'relnamespace'], 'pg_proc' => ['proname', 'pronamespace']] as $catalog => [$name, $ns]) {
            self::assertSame(0, $owner->scalar("SELECT count(*) FROM {$catalog} WHERE {$ns} = 'public'::regnamespace AND starts_with({$name}, 'billium_')"));
        }
        self::assertSame(0, $owner->scalar("SELECT count(*) FROM pg_trigger t JOIN pg_class c ON c.oid = t.tgrelid WHERE c.relnamespace = 'public'::regnamespace AND starts_with(t.tgname, 'billium_')"));
        self::assertNotNull($owner->scalar("SELECT to_regclass('commerce.billium_document_delivery')"));

        $this->app->instance(CallerContext::class, FixedCallerContext::default());
        $this->app->instance(FinancialSessionAdmission::class, $tokens = new FixedSessionAdmission);
        $installation = $this->app->make(Installation::class);
        $installation->init('inst-test');
        SimulatedFinancialAuthorityEvidence::reset();
        $authority = SimulatedFinancialAuthorityEvidence::install($this->app);
        $authority->issueTransition('open', 'open-1', ['owner-1', 1, 1, 1, 'evidence:open-1']);
        $installation->openSession('open-1', 'owner-1', 1, 1, 1, 'evidence:open-1');
        $authority->issueTransition('activate', 'activate-1', [1, 'certificate:1', 'admission:1', 'evidence:activate-1']);
        $installation->activateSession('activate-1', 1, 'certificate:1', 'admission:1', 'evidence:activate-1');
        $tokens->set(FixedSessionAdmission::token('inst-test'));
        SimulatedFinancialAuthorityEvidence::admitCurrent($this->app);
        $account = new BillingAccountScope('seller-a', 'test', 'account');
        $ledger = $this->app->make(Ledger::class);
        $ledger->recordObligation(new RecordObligation('record', $account, 'ob', 'basis', 'buyer', 'component',
            new Money(12550, Currency::of('RUB')), 'sha256:'.str_repeat('a', 64)));
        $runtime->enableQueryLog();
        $result = $ledger->createInvoice(new CreateInvoice('create', $account, 'invoice', 'buyer', [new InvoiceLineInput('ob')]));
        self::assertTrue($result->accepted, $result->detail);
        $sql = implode("\n", array_column($runtime->getQueryLog(), 'query'));
        self::assertStringContainsString('"commerce"."billium_module_state"', $sql);
        self::assertStringContainsString('"commerce"."billium_lock_obligation"', $sql);
        self::assertDoesNotMatchRegularExpression('/"?public"?\./i', $sql);
        foreach (['UPDATE commerce.billium_obligation SET amount_due_minor = 0', 'DELETE FROM commerce.billium_obligation'] as $statement) {
            try {
                $runtime->statement($statement);
                self::fail('Protected ledger write accepted');
            } catch (QueryException $error) {
                self::assertSame('42501', $error->getCode());
            }
        }

        $index = 'billium_recovery_idx';
        try {
            $owner->statement("CREATE UNIQUE INDEX CONCURRENTLY {$index} ON commerce.billium_event_contract (status)");
            self::fail('Expected duplicate seed contract statuses');
        } catch (QueryException $error) {
            self::assertSame('23505', $error->getCode());
        }
        $valid = fn () => $owner->scalar('SELECT indisvalid FROM pg_index WHERE indexrelid = to_regclass(?)', ['commerce.'.$index]);
        self::assertFalse($valid());
        OnlineDdl::createIndexConcurrently($owner, $index, "CREATE INDEX CONCURRENTLY {$index} ON commerce.billium_event_contract (status)", schema: 'commerce');
        self::assertTrue($valid());
        self::assertSame(0, $owner->scalar("SELECT count(*) FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relname = ?", [$index]));
    }
}
