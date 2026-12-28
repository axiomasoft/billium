use std::{error::Error, sync::Arc};

use billium_collection::{
    CollectionConsentGuard, CollectionNotification, CollectionNotificationPort, ConsentFence,
    ConsentKey, HostConsentAuthority,
};
use billium_ports::PortFuture;
use billium_store_pg::{ExecutionContext, FinancialContext, PgCollection, PgDunning, PgStore};
use serde::Deserialize;

use super::transport::{Call, Endpoint, EndpointConfig, Transport};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CollectionConfig {
    pub namespace: String,
    #[serde(default)]
    manage: bool,
    guard: EndpointConfig,
    notifications: EndpointConfig,
}

pub(super) struct InstalledCollection {
    pub guard: Arc<dyn CollectionConsentGuard<FinancialContext>>,
    pub services: (PgCollection, PgDunning, ExecutionContext),
}

struct CollectionHost {
    transport: Arc<Transport>,
    namespace: String,
    guard: Endpoint,
    notifications: Endpoint,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Authority {
    key: ConsentKey,
    fence: ConsentFence,
    active: bool,
}

impl CollectionConfig {
    pub(super) fn build(
        self,
        transport: Arc<Transport>,
        store: &PgStore,
        context: &FinancialContext,
    ) -> Result<InstalledCollection, Box<dyn Error>> {
        let context = ExecutionContext::new(context.clone(), &self.namespace, self.manage)?;
        let host = Arc::new(CollectionHost {
            transport,
            namespace: self.namespace,
            guard: self.guard.build()?,
            notifications: self.notifications.build()?,
        });
        Ok(InstalledCollection {
            guard: host.clone(),
            services: (
                PgCollection::new(store.clone(), host.clone()),
                PgDunning::new(store.clone(), host.clone()).with_collection_guard(host),
                context,
            ),
        })
    }
}

impl CollectionConsentGuard<FinancialContext> for CollectionHost {
    fn current_authority<'a>(
        &'a self,
        scope: &'a FinancialContext,
        key: &'a ConsentKey,
    ) -> PortFuture<'a, HostConsentAuthority> {
        Box::pin(async move {
            let authority: Authority = self
                .transport
                .invoke(
                    &self.guard,
                    Call {
                        operation: "collection.authority",
                        scope: scope.into(),
                        binding: "collection",
                        namespace: Some(&self.namespace),
                        idempotency_key: None,
                    },
                    key,
                )
                .await?;
            Ok(HostConsentAuthority {
                key: authority.key,
                fence: authority.fence,
                active: authority.active,
            })
        })
    }
}

impl CollectionNotificationPort<FinancialContext> for CollectionHost {
    fn deliver<'a>(
        &'a self,
        scope: &'a FinancialContext,
        message: &'a CollectionNotification,
    ) -> PortFuture<'a, ()> {
        Box::pin(async move {
            Ok(self
                .transport
                .invoke(
                    &self.notifications,
                    Call {
                        operation: "collection.notify",
                        scope: scope.into(),
                        binding: "collection",
                        namespace: Some(&self.namespace),
                        idempotency_key: Some(message.message_id.as_str()),
                    },
                    message,
                )
                .await?)
        })
    }
}
