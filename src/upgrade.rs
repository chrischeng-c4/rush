// The event loop owns admission. Preparing never tears down a live request.
impl DaemonState {
    /// Writes the `upgrading` marker in the name of this process.
    fn claim_marker(&self) -> io::Result<()> {
        let content = format!("{}{}", ipc::MARKER_PID, self.pid);
        atomic(&self.dir.join("upgrading"), content.as_bytes())
    }
    fn busy(&self) -> bool {
        !self.active_cmds.is_empty()
            || self.gate_active != 0
            || !self.gate_queue.is_empty()
            || !self.fifo_gate_queue.is_empty()
            || self.gh_pool.pending.load(Ordering::SeqCst) != 0
    }
    fn activity(&mut self) {
        self.idle_since = ipc::mono_ns();
        self.cancel();
    }
    fn cancel(&mut self) {
        if self.prepared.take().is_some() {
            let _ = fs::remove_file(self.dir.join("upgrading"));
        }
    }
    fn control(&mut self, op: &str, req: &Json) -> Option<String> {
        let now = ipc::mono_ns();
        if self
            .prepared
            .is_some_and(|t| now.saturating_sub(t) > 10_000_000_000)
        {
            self.cancel()
        }
        let fail = |why: &str| format!("{{\"ok\":false,\"error\":\"{why}\"}}\n");
        if SHUTDOWN.load(Ordering::SeqCst) {
            return Some(fail("upgrading"));
        }
        if self.candidate {
            match op {
                "status" => return None,
                "activate" if self.state_ok && req.get_u64("pid") == Some(self.pid as u64) => {
                    self.candidate = false;
                    self.dirty = true;
                    let _ = fs::remove_file(self.dir.join("upgrading"));
                    return Some("{\"ok\":true}\n".into());
                }
                _ => return Some(fail("upgrading")),
            }
        }
        if self.prepared.is_some()
            && !matches!(
                op,
                "status" | "cancel_upgrade" | "shutdown_for_upgrade" | "history" | "gate_release"
            )
        {
            return Some(fail("upgrading"));
        }
        match op {
            "prepare_upgrade" => {
                // A worker ends a request without a message to the event loop.
                let idle = self.idle_since.max(self.gh_pool.done_ns.load(Ordering::SeqCst));
                if self.busy() || now.saturating_sub(idle) < 10_000_000_000 {
                    return Some(fail("busy"));
                }
                if req.get_u64("pid").is_some_and(|p| p != self.pid as u64) {
                    return Some(fail("stale"));
                }
                self.flush_stats_atomic();
                if !self.state_ok || self.claim_marker().is_err() {
                    return Some(fail("checkpoint"));
                }
                self.prepared = Some(now);
            }
            "cancel_upgrade" => self.cancel(),
            "shutdown_for_upgrade" => {
                if self.prepared.is_none()
                    || self.busy()
                    || req.get_u64("pid") != Some(self.pid as u64)
                {
                    return Some(fail("busy"));
                }
                self.flush_stats_atomic();
                if !self.state_ok {
                    self.cancel();
                    return Some(fail("checkpoint"));
                }
                self.handoff = true;
                SHUTDOWN.store(true, Ordering::SeqCst);
            }
            "gate_acquire" | "gh_read" | "gh_write" | "glab_read" | "glab_write"
            | "gcloud_read" | "gws_read" | "kubectl_read" => {
                self.activity();
                return None;
            }
            _ => return None,
        }
        Some("{\"ok\":true}\n".into())
    }
}
