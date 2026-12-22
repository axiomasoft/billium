<?php

declare(strict_types=1);

namespace Billium\Laravel;

use Billium\Laravel\Host\Endpoint;
use Billium\Laravel\Wire\SignedTransport;
use Illuminate\Contracts\Config\Repository;
use Illuminate\Contracts\Foundation\Application;
use Illuminate\Http\Client\Factory;
use Illuminate\Routing\Router;
use Illuminate\Support\ServiceProvider;
use InvalidArgumentException;

final class BilliumServiceProvider extends ServiceProvider
{
    public function register(): void
    {
        $this->mergeConfigFrom(__DIR__.'/../config/billium.php', 'billium');
        $this->app->singleton(SignedTransport::class, static function (Application $app): SignedTransport {
            $config = $app->make(Repository::class);
            return new SignedTransport(
                $app->make(Factory::class),
                self::configString($config, 'origin'),
                self::configString($config, 'client_kid'),
                self::configString($config, 'client_seed'),
                self::configString($config, 'server_kid'),
                self::configString($config, 'server_public_key'),
                [
                    'seller_ref' => $config->get('billium.seller_ref'),
                    'tenant' => self::configString($config, 'tenant_id'),
                    'installation_ref' => self::configString($config, 'installation_ref'),
                    'environment' => self::configString($config, 'environment'),
                    'ca_pem' => $config->get('billium.ca_pem'),
                    'client_cert_pem' => $config->get('billium.client_cert_pem'),
                    'client_key_pem' => $config->get('billium.client_key_pem'),
                ],
            );
        });
        foreach ([
            ReceivablesClient::class, CommercialClient::class, UsageClient::class, DocumentsClient::class,
            ExecutionTaskClient::class, CollectionClient::class, EventFeedClient::class, ReceiptRecoveryClient::class,
        ] as $client) {
            $this->app->bind($client);
        }
        $this->app->bind(LedgerClient::class, static function (Application $app): LedgerClient {
            $config = $app->make(Repository::class);
            return new LedgerClient(
                $app->make(SignedTransport::class),
                self::configString($config, 'installation_ref'),
                self::configString($config, 'environment'),
                self::configString($config, 'seller_ref'),
            );
        });
    }

    public function boot(Router $router, Repository $config): void
    {
        if ($config->get('billium.spi.enabled') === true) {
            $router->post('/billium/host-spi/v1', Endpoint::class);
        }
    }

    private static function configString(Repository $config, string $key): string
    {
        $value = $config->get('billium.'.$key);
        if (!is_string($value) || trim($value) === '') {
            $variable = 'BILLIUM_'.strtoupper($key);
            throw new InvalidArgumentException("Missing Billium configuration billium.{$key}. Set {$variable} from the server grant.");
        }

        return $value;
    }
}
