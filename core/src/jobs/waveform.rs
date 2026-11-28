//! One cancelable, ephemeral whole-source analysis owner, independent of Jobs
//! and preview media resources. Callers run this synchronous API off the UI thread.
use super::*;

pub(super) struct WaveformWork {
    generation: String,
    source_id: String,
    token: Arc<CancellationToken>,
}
impl Runtime {
    pub fn waveform(
        &self,
        id: &str,
        stream_id: &str,
        token: Arc<CancellationToken>,
    ) -> Result<crate::AudioWaveform, EngineError> {
        // Hold the cloned asset's document-access lease through decoder exit,
        // including when another thread releases the workspace or closes Engine.
        let source = self.asset(id)?;
        let stream = source
            .info
            .streams
            .iter()
            .find(|stream| stream.id == stream_id && stream.kind == crate::StreamKind::Audio)
            .ok_or_else(|| {
                configuration::invalid("Select an inspected audio stream for the waveform.")
            })?
            .clone();
        let generation = uuid::Uuid::new_v4().to_string();
        {
            let control = self.control.lock().map_err(internal)?;
            if control.stop {
                return Err(EngineError::Cancelled);
            }
            let mut current = self.waveform.lock().map_err(internal)?;
            if let Some(old) = current.as_ref() {
                old.token.cancel();
            }
            *current = Some(WaveformWork {
                generation: generation.clone(),
                source_id: id.into(),
                token: token.clone(),
            });
        }
        let result = (|| {
            // Only this slot serializes waveform decoders. It does not hold the
            // engine/control/assets locks or the independent preview/job slots.
            let _slot = self.waveform_slot.lock().map_err(internal)?;
            if token.is_cancelled() || !self.assets.lock().map_err(internal)?.contains_key(id) {
                return Err(EngineError::Cancelled);
            }
            let opened = self.provider.open_source(source.locator.clone())?;
            let input = Input::open(opened, self.provider.clone(), token.clone())?;
            if input.source_identity()? != source.info.source_identity {
                return Err(EngineError::SourceAccess {
                    detail:
                        "The original source changed before waveform preparation. Select it again."
                            .into(),
                });
            }
            media::waveform::analyze(input, &source.info, id.into(), &stream, token.clone())
        })();
        let mut current = self.waveform.lock().map_err(internal)?;
        let owns_generation = current
            .as_ref()
            .is_some_and(|work| work.generation == generation);
        if owns_generation {
            *current = None;
        }
        if token.is_cancelled()
            || !owns_generation
            || !self.assets.lock().map_err(internal)?.contains_key(id)
        {
            return Err(EngineError::Cancelled);
        }
        result
    }
    pub(crate) fn release_waveform(&self, id: &str) {
        if let Ok(mut current) = self.waveform.lock() {
            if current.as_ref().is_some_and(|work| work.source_id == id) {
                if let Some(work) = current.take() {
                    work.token.cancel();
                }
            }
        }
    }
    pub(super) fn cancel_waveform(&self) {
        if let Ok(mut current) = self.waveform.lock() {
            if let Some(work) = current.take() {
                work.token.cancel();
            }
        }
    }
}
