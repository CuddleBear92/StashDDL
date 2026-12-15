//! App-initiated network work can take a lease covering the connection *and*
//! the response body. A pause closes admission and invalidates those leases.
use std::future::Future;
use tokio::sync::watch;

#[derive(Clone, Copy, Default)]
struct State {
    paused: bool,
    generation: u64,
    active: usize,
}

pub(crate) struct NetworkGate(watch::Sender<State>);

pub(crate) struct Lease<'a> {
    gate: &'a NetworkGate,
    state: watch::Receiver<State>,
    generation: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Paused;

impl NetworkGate {
    pub(crate) fn new(paused: bool) -> Self {
        Self(watch::Sender::new(State {
            paused,
            ..State::default()
        }))
    }

    pub(crate) fn set_paused(&self, paused: bool) {
        self.0.send_if_modified(|s| {
            if s.paused == paused {
                return false;
            }
            if paused {
                s.generation = s.generation.wrapping_add(1);
            }
            s.paused = paused;
            true
        });
    }

    pub(crate) fn is_paused(&self) -> bool {
        self.0.borrow().paused
    }

    /// Use the same lock for opening admission and counting active work;
    /// when pause wins, the supplied future is never polled.
    pub(crate) fn enter(&self) -> Result<Lease<'_>, Paused> {
        let state = self.0.subscribe();
        let mut generation = None;
        self.0.send_if_modified(|s| {
            if s.paused {
                return false;
            }
            s.active += 1;
            generation = Some(s.generation);
            true
        });
        Ok(Lease {
            gate: self,
            state,
            generation: generation.ok_or(Paused)?,
        })
    }

    pub(crate) async fn wait_for_idle(&self) {
        let mut state = self.0.subscribe();
        let _ = state.wait_for(|s| s.active == 0).await;
    }
}

impl Lease<'_> {
    /// Reuse a lease across request headers, reads, and retry waits so a
    /// quick pause/resume cannot accidentally restart an old request.
    pub(crate) async fn run<T>(&mut self, work: impl Future<Output = T>) -> Result<T, Paused> {
        let generation = self.generation;
        tokio::select! {
            biased;
            _ = self.state.wait_for(|s| s.generation != generation) => Err(Paused),
            result = work => Ok(result),
        }
    }
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        self.gate.0.send_modify(|s| s.active -= 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;

    #[tokio::test]
    async fn pause_revokes_existing_leases_and_waits_for_workers() {
        let gate = NetworkGate::new(false);
        let mut before = gate.enter().unwrap();
        gate.set_paused(true);
        assert!(gate.is_paused());
        assert!(gate.enter().is_err());
        assert_eq!(before.run(pending::<()>()).await, Err(Paused));
        gate.set_paused(false);
        assert_eq!(before.run(async { 1 }).await, Err(Paused));
        assert_eq!(gate.enter().unwrap().run(async { 2 }).await, Ok(2));

        let mut idle = Box::pin(gate.wait_for_idle());
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        assert!(idle.as_mut().poll(&mut cx).is_pending());
        drop(before);
        idle.await;

        let restarted = NetworkGate::new(true);
        assert!(restarted.enter().is_err());
    }

    #[tokio::test]
    async fn pause_drops_an_active_tcp_transfer() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};
        use tokio::sync::oneshot;

        let gate = NetworkGate::new(false);
        let mut permit = gate.enter().unwrap();
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let (connected, ready) = oneshot::channel();
        let transfer = permit.run(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream.write_all(b"x").await.unwrap();
            connected.send(()).unwrap();
            stream.read_u8().await.unwrap();
        });
        let exercise = async {
            ready.await.unwrap();
            let (mut remote, _) = server.accept().await.unwrap();
            assert_eq!(remote.read_u8().await.unwrap(), b'x');
            gate.set_paused(true);
            assert_eq!(remote.read(&mut [0]).await.unwrap(), 0);
        };
        let (result, ()) = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            async { tokio::join!(transfer, exercise) },
        )
        .await.unwrap();
        assert_eq!(result, Err(Paused));
        drop(permit);
        gate.wait_for_idle().await;
    }
}
