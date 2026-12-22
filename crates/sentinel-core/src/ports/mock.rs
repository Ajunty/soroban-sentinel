//! In-memory mock implementation of `LedgerReader` for offline unit testing.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;

use crate::domain::burn_rate::LedgerCloseSample;
use crate::error::{SentinelError, SentinelResult};
use crate::ports::reader::{LatestLedgerInfo, LedgerReader, RawLedgerEntry};
use stellar_xdr::curr::{
    ContractCodeEntry, ContractCodeEntryExt, ContractDataDurability, ContractDataEntry,
    ContractExecutable, ExtensionPoint, Hash, LedgerEntryData, Limits, ScAddress,
    ScContractInstance, ScMap, ScVal, WriteXdr,
};

/// In-memory mock implementation of [`LedgerReader`].
#[derive(Debug, Clone, Default)]
pub struct MockLedgerReader {
    latest_ledger: Arc<Mutex<Option<LatestLedgerInfo>>>,
    entries: Arc<Mutex<Vec<RawLedgerEntry>>>,
    velocity: Arc<Mutex<Option<f64>>>,
    close_samples: Arc<Mutex<Option<Vec<LedgerCloseSample>>>>,
    injected_error: Arc<Mutex<Option<SentinelError>>>,
    transient_errors: Arc<Mutex<VecDeque<SentinelError>>>,
    latency: Arc<Mutex<Duration>>,
}

impl MockLedgerReader {
    /// Create a new empty `MockLedgerReader`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the stubbed latest ledger response.
    pub fn with_latest_ledger(self, sequence: u32, protocol_version: u32) -> Self {
        *self.latest_ledger.lock().unwrap() =
            Some(LatestLedgerInfo::new(sequence, protocol_version));
        self
    }

    /// Set the stubbed ledger close velocity in seconds per ledger.
    pub fn with_velocity(self, velocity: f64) -> Self {
        *self.velocity.lock().unwrap() = Some(velocity);
        self
    }

    /// Set the stubbed ledger close history used for burn rate calculation.
    pub fn with_close_samples(self, samples: Vec<LedgerCloseSample>) -> Self {
        *self.close_samples.lock().unwrap() = Some(samples);
        self
    }

    /// Add a single raw ledger entry to the mock storage.
    pub fn with_entry(self, entry: RawLedgerEntry) -> Self {
        self.entries.lock().unwrap().push(entry);
        self
    }

    /// Add multiple raw ledger entries to the mock storage.
    pub fn with_entries(self, entries: Vec<RawLedgerEntry>) -> Self {
        self.entries.lock().unwrap().extend(entries);
        self
    }

    /// Injects an error that will be returned by all calls.
    pub fn with_error(self, error: SentinelError) -> Self {
        *self.injected_error.lock().unwrap() = Some(error);
        self
    }

    /// Queue `n` transient failures. Each reader call consumes one queued error before
    /// returning to the configured response. Pass either RPC timeout or response errors.
    pub fn fail_next_n_calls(self, n: usize, error: SentinelError) -> Self {
        self.transient_errors
            .lock()
            .unwrap()
            .extend(std::iter::repeat(error).take(n));
        self
    }

    /// Delay each reader call by a fixed amount of simulated time.
    pub fn with_latency(self, latency: Duration) -> Self {
        *self.latency.lock().unwrap() = latency;
        self
    }

    /// Add a valid contract instance entry with optional storage map.
    pub fn with_instance_map(
        self,
        contract_id: [u8; 32],
        wasm_hash: [u8; 32],
        storage: Option<ScMap>,
        live_until: u32,
        last_modified: u32,
    ) -> Self {
        let data = LedgerEntryData::ContractData(ContractDataEntry {
            ext: ExtensionPoint::V0,
            contract: ScAddress::Contract(Hash(contract_id)),
            key: ScVal::LedgerKeyContractInstance,
            durability: ContractDataDurability::Persistent,
            val: ScVal::ContractInstance(ScContractInstance {
                executable: ContractExecutable::Wasm(Hash(wasm_hash)),
                storage,
            }),
        });
        self.with_xdr_entry(
            crate::adapters::xdr_keys::derive_contract_instance_key(&contract_id)
                .expect("valid contract instance key"),
            data,
            live_until,
            last_modified,
        )
    }

    /// Add a valid WASM `ContractCode` entry.
    pub fn with_wasm_code(
        self,
        wasm_hash: [u8; 32],
        wasm: Vec<u8>,
        live_until: u32,
        last_modified: u32,
    ) -> Self {
        let data = LedgerEntryData::ContractCode(ContractCodeEntry {
            ext: ContractCodeEntryExt::V0,
            hash: Hash(wasm_hash),
            code: wasm.try_into().expect("WASM code must fit XDR limits"),
        });
        self.with_xdr_entry(
            crate::adapters::xdr_keys::derive_contract_code_key(&wasm_hash)
                .expect("valid contract code key"),
            data,
            live_until,
            last_modified,
        )
    }

    /// Add a persistent contract storage entry.
    pub fn with_persistent_scval(
        self,
        contract_id: [u8; 32],
        key: ScVal,
        value: ScVal,
        live_until: u32,
        last_modified: u32,
    ) -> Self {
        self.with_scval(
            contract_id,
            key,
            value,
            ContractDataDurability::Persistent,
            live_until,
            last_modified,
        )
    }

    /// Add a temporary contract storage entry.
    pub fn with_temporary_scval(
        self,
        contract_id: [u8; 32],
        key: ScVal,
        value: ScVal,
        live_until: u32,
        last_modified: u32,
    ) -> Self {
        self.with_scval(
            contract_id,
            key,
            value,
            ContractDataDurability::Temporary,
            live_until,
            last_modified,
        )
    }

    fn with_scval(
        self,
        contract_id: [u8; 32],
        key: ScVal,
        value: ScVal,
        durability: ContractDataDurability,
        live_until: u32,
        last_modified: u32,
    ) -> Self {
        let ledger_key =
            stellar_xdr::curr::LedgerKey::ContractData(stellar_xdr::curr::LedgerKeyContractData {
                contract: ScAddress::Contract(Hash(contract_id)),
                key: key.clone(),
                durability,
            });
        let data = LedgerEntryData::ContractData(ContractDataEntry {
            ext: ExtensionPoint::V0,
            contract: ScAddress::Contract(Hash(contract_id)),
            key,
            durability,
            val: value,
        });
        self.with_xdr_entry(
            ledger_key
                .to_xdr_base64(Limits::none())
                .expect("valid ledger key"),
            data,
            live_until,
            last_modified,
        )
    }

    fn with_xdr_entry(
        self,
        key: String,
        data: LedgerEntryData,
        live_until: u32,
        last_modified: u32,
    ) -> Self {
        let entry = data
            .to_xdr_base64(Limits::none())
            .expect("valid ledger entry XDR");
        self.with_entry(RawLedgerEntry::new(key, entry, live_until, last_modified))
    }

    async fn before_call(&self) -> SentinelResult<()> {
        let latency = *self.latency.lock().unwrap();
        if !latency.is_zero() {
            tokio::time::sleep(latency).await;
        }
        let transient = self.transient_errors.lock().unwrap().pop_front();
        if let Some(error) = transient.or_else(|| self.injected_error.lock().unwrap().clone()) {
            return Err(error);
        }
        Ok(())
    }
}

#[async_trait]
impl LedgerReader for MockLedgerReader {
    async fn get_latest_ledger(&self) -> SentinelResult<LatestLedgerInfo> {
        self.before_call().await?;

        let guard = *self.latest_ledger.lock().unwrap();
        guard.ok_or_else(|| SentinelError::RpcResponseError {
            code: -1,
            message: "Mock latest ledger not configured".to_string(),
        })
    }

    async fn get_ledger_entries(
        &self,
        keys_xdr_base64: &[String],
    ) -> SentinelResult<Vec<RawLedgerEntry>> {
        self.before_call().await?;

        let guard = self.entries.lock().unwrap();
        let matched = guard
            .iter()
            .filter(|entry| keys_xdr_base64.contains(&entry.key_xdr_base64))
            .cloned()
            .collect();
        Ok(matched)
    }

    async fn get_ledger_close_velocity(&self, _latest_ledger: u32) -> SentinelResult<Option<f64>> {
        self.before_call().await?;
        Ok(*self.velocity.lock().unwrap())
    }

    async fn get_ledger_close_samples(
        &self,
        _latest_ledger: u32,
        _sample_window: u32,
    ) -> SentinelResult<Option<Vec<LedgerCloseSample>>> {
        self.before_call().await?;
        Ok(self.close_samples.lock().unwrap().clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_mock_reader_latest_ledger() {
        let mock = MockLedgerReader::new().with_latest_ledger(5_432_100, 21);

        let info = mock.get_latest_ledger().await.unwrap();
        assert_eq!(info.sequence, 5_432_100);
        assert_eq!(info.protocol_version, 21);
    }

    #[tokio::test]
    async fn test_mock_reader_unconfigured_latest_ledger_error() {
        let mock = MockLedgerReader::new();
        let result = mock.get_latest_ledger().await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_mock_reader_filtered_entries() {
        let entry1 = RawLedgerEntry::new("key_1", "val_1", 6_000_000, 5_000_000);
        let entry2 = RawLedgerEntry::new("key_2", "val_2", 6_500_000, 5_100_000);
        let entry3 = RawLedgerEntry::new("key_3", "val_3", 7_000_000, 5_200_000);

        let mock =
            MockLedgerReader::new().with_entries(vec![entry1.clone(), entry2.clone(), entry3]);

        let queried = mock
            .get_ledger_entries(&["key_1".to_string(), "key_2".to_string()])
            .await
            .unwrap();

        assert_eq!(queried.len(), 2);
        assert_eq!(queried[0], entry1);
        assert_eq!(queried[1], entry2);
    }

    #[tokio::test]
    async fn test_mock_reader_injected_error() {
        let mock = MockLedgerReader::new().with_error(SentinelError::RpcConnectionTimeout(
            "mock timeout".to_string(),
        ));

        let res_latest = mock.get_latest_ledger().await;
        assert!(matches!(
            res_latest,
            Err(SentinelError::RpcConnectionTimeout(_))
        ));

        let res_entries = mock.get_ledger_entries(&["any_key".to_string()]).await;
        assert!(matches!(
            res_entries,
            Err(SentinelError::RpcConnectionTimeout(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn test_mock_reader_latency_uses_deterministic_tokio_time() {
        let mock = MockLedgerReader::new()
            .with_latest_ledger(10, 22)
            .with_latency(Duration::from_secs(5));
        let request = tokio::spawn(async move { mock.get_latest_ledger().await });
        tokio::task::yield_now().await;
        assert!(!request.is_finished());
        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(request.await.unwrap().unwrap().sequence, 10);
    }
}
