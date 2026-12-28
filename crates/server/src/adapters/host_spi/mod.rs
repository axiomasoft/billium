mod collection;
mod documents;
mod payment;
mod transport;

use std::{error::Error, sync::Arc, time::Duration};

use billium_api::HostSpi;
use billium_store_pg::{FinancialContext, PgStore};
use billium_wire::Ed25519Signer;
use serde::Deserialize;

use transport::Transport;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpiConfig {
    payment: Option<payment::PaymentConfig>,
    rendering: Option<documents::RenderConfig>,
    collection: Option<collection::CollectionConfig>,
}

impl SpiConfig {
    pub(crate) fn has_payment(&self) -> bool {
        self.payment.is_some()
    }

    pub(crate) fn has_collection(&self) -> bool {
        self.collection.is_some()
    }

    pub(crate) fn validate_collection(&self) -> Result<(), Box<dyn Error>> {
        if let Some(collection) = &self.collection
            && self
                .payment
                .as_ref()
                .is_none_or(|payment| payment.namespace != collection.namespace)
        {
            return Err("collection requires a payment SPI in the same namespace".into());
        }
        Ok(())
    }

    pub(crate) fn build(
        self,
        store: &PgStore,
        context: &FinancialContext,
        signer: Ed25519Signer,
    ) -> Result<HostSpi, Box<dyn Error>> {
        self.validate_collection()?;
        if self.payment.is_none() && self.rendering.is_none() && self.collection.is_none() {
            return Ok(HostSpi::default());
        }
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(2))
            .build()?;
        let transport = Arc::new(Transport { client, signer });
        let collection = self
            .collection
            .map(|config| config.build(transport.clone(), store, context))
            .transpose()?;
        let guard = collection.as_ref().map(|installed| installed.guard.clone());
        Ok(HostSpi {
            execution: self
                .payment
                .map(|config| config.build(transport.clone(), store, context, guard))
                .transpose()?,
            rendering: self
                .rendering
                .map(|config| config.build(transport, store))
                .transpose()?,
            collection: collection.map(|installed| installed.services),
        })
    }
}
