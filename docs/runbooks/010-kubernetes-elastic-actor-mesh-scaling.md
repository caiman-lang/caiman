# Kubernetes elastic actor-mesh scaling

Status: current
Area: operations
Covers: std/actor_mesh/discovery.cm, std/actor_mesh/supervisor.cm, std/actor_mesh/rebalance.cm, std/actor_mesh/host.cm, std/actor_mesh/failover.cm, docs/spec/STD_ACTOR_MESH.md

Grow and shrink an actor mesh without losing a message. `std/actor_mesh/discovery.cm` finds peers through headless DNS SRV records with an A/AAAA fallback and an anti-flap window; `std/actor_mesh/rebalance.cm` moves slots between pods in waves; `std/actor_mesh/failover.cm` fences an old owner; `std/actor_mesh/supervisor.cm` quarantines a message that keeps failing.

## When to use

- The mesh membership changes because pods are added or removed.
- A slot must move to another pod without two owners.
- A message keeps crashing its handler and must be quarantined instead of retried forever.

## Preconditions

- A headless service publishes one SRV record per pod, with a stable pod name and the mesh port.
- Each pod can resolve the service name and reach the other pods on the mesh port.
- For `require_mtls: true`, an mTLS context and an authorized SPIFFE identity per pod (runbook 002).
- The application answers the DNS and verification channels; `std` sends the queries, it does not run a resolver.

## Steps

### 1. Build the SRV answer the discovery loop expects

<!-- caiman-check: run $PROTO $PROG -->
```caiman
import std.data;
import std.io;
import std.actor_mesh.discovery;

pub fn main() {
    var srv = disc_srv_pack_init();
    discard disc_srv_pack_add(srv, 7000, 10, bytes_from_str("pod-a.prod.svc.cluster.local"), bytes_from_str("pod-a"));
    discard disc_srv_pack_add(srv, 7000, 10, bytes_from_str("pod-b.prod.svc.cluster.local"), bytes_from_str("pod-b"));
    print("srv records", bytes_get_be(srv, 0, 2));
    print("node id a", disc_node_id_for(bytes_from_str("pod-a.prod.svc.cluster.local"), 7000));
    print("node id b", disc_node_id_for(bytes_from_str("pod-b.prod.svc.cluster.local"), 7000));
}
```

`disc_srv_pack_init` and `disc_srv_pack_add` build the wire shape the parser reads; `disc_a_pack_init` and `disc_a_pack_add` do the same for the A/AAAA fallback. `disc_node_id_for(fqdn, port)` is the canonical node id the topology is sorted by, so two pods agree on the order of the same answer.

### 2. Poll for a stable topology

<!-- caiman-check: run $CAIMAN check $PROG -->
```caiman
import std.data;
import std.io;
import std.actor_mesh.discovery;

fn target(): DnsTargetCfg {
    DnsTargetCfg {
        service_name: bytes_from_str("ledger"),
        namespace_dns: bytes_from_str("prod.svc.cluster.local"),
        port_name: bytes_from_str("mesh"),
        poll_ms: 1000,
        stabilization_ms: 3000,
        require_mtls: true,
    }
}

pub fn main() with Suspend, Clock {
    let cfg = target();
    let dns_port: Channel[MeshDnsQueryReq] = channel(4, Block);
    let auth_port: Channel[MeshPeerVerifyReq] = channel(4, Block);
    let topo_ch: Channel[MeshTopology] = channel(4, Block);
    let stop_ch: Channel[Int] = channel(1, Block);
    let ports = DiscPorts { dns_port: dns_port, auth_port: auth_port, topo_ch: topo_ch, stop_ch: stop_ch };
    var st = disc_state_new(7000);
    let dns_rep: Channel[MeshDnsQueryResp] = channel(1, Block);
    let auth_rep: Channel[Bool] = channel(1, Block);
    match disc_poll_once(st, cfg, ports, dns_rep, auth_rep, 0) {
        Some(topo) => { print("endpoints", topo.count); },
        None => { print("topology unchanged"); },
    }
}
```

- `disc_poll_once(st, cfg, ports, dns_rep, auth_rep, now_ms)` queries SRV first and falls back to the host name when SRV fails or holds zero records. With `require_mtls` it verifies every candidate through `auth_port` before it is committed.
- A candidate set must stay unchanged for `stabilization_ms` before it becomes the active topology, so a flapping pod does not move slots. When nothing changed, the call answers `None`.
- A committed topology is a `MeshTopology { epoch, endpoints, count, healthy }`; `healthy` is false when there are no endpoints. `disc_topo_count` and `disc_topo_get` read it, and `disc_topo_pack_pods` packs the pod list for a peer.
- `discovery_run_loop(cfg, ports, default_port)` runs the same poll on `poll_ms` until `stop_ch` is signalled, and sends every new topology on `topo_ch`. `disc_state_new(default_port)` is the state buffer, reused across polls.

A headless service is the operator's own manifest; nothing in the repository ships one:

```text
apiVersion: v1
kind: Service
metadata:
  name: ledger
  namespace: prod
spec:
  clusterIP: None
  selector:
    app: ledger
  ports:
    - name: mesh
      port: 7000
      targetPort: 7000
```

### 3. Own slots and move them in waves

- `mesh_hrw_owner(slot_id, pods, count)` gives the owner of a slot for a pod set, and `mesh_hrw_ranked_owners` gives the fallback order. A pod that joins or leaves changes the owner of a few slots only.
- `rebalance_compute_migrations` lists the slots that must move, `rebalance_plan_waves` splits them into waves, and `rebalance_handoff_slot` performs one handoff. `rebalance_wave_out_new`, `rebalance_wave_migrated`, `rebalance_wave_count` and `rebalance_wave_max_ms` report progress.
- `rebalance_pods_new`, `rebalance_pods_add` and `rebalance_pods_set_active` keep the pod set the owner function reads.

### 4. Take over a slot with a fence

`failover_takeover_slot(dir, lg, slot_id, grant, snap_bytes, idem_out)` takes over a slot with a lease grant and a state snapshot, and answers a `TakeoverResult`. `failover_ledger_check_self_fence(grant, now_ms)` tells an owner that its lease is no longer valid. `failover_ledger_produce` and `failover_ledger_produce_barrier` refuse to publish once the ledger says the slot moved; `failover_reconcile_ambiguous` settles a produce whose outcome is unknown. `failover_graceful_drain(lp, dir, holder_id)` releases every slot the holder owns locally, with its leases, and returns how many it released.

### 5. Quarantine a message that keeps failing

<!-- caiman-check: run $PROTO $PROG -->
```caiman
import std.data;
import std.io;
import std.actor_mesh.supervisor;

pub fn main() {
    let cfg = sup_cfg_default(RestartStrategy::OneForOne);
    print("max restarts", cfg.max_restarts);
    print("poison threshold", cfg.poison_threshold);
    print("backoff base ms", cfg.backoff.base_ms);
    print("backoff max ms", cfg.backoff.max_ms);
    var st = sup_state_new(cfg, 4);
    print("state bytes", bytes_len(st));
    print("poison reply bytes", bytes_len(sup_reply_encode_poison()));
}
```

`sup_on_envelope_fault(st, scratch, cfg, idx, dlq_sink, env)` fingerprints the envelope, counts the strikes of that fingerprint, and at `poison_threshold` (3 by default) seals an audit frame, sends a `DlqQuarantineRecord { slot_id, env_hash_ch64, fault_code, audit_frame, payload }` on `dlq_sink`, answers the caller with the poison reply and returns `SupDirective::QuarantineAndResume(slot_id)`. When the DLQ channel is full it pauses the child instead (`EscalateAndPause`). `sup_verify_audit_frame` checks a sealed frame, and `sup_backoff_ms(cfg, attempt, seed)` gives the restart delay.

The DLQ is a channel: the application drains it, persists what it needs and decides what to replay.

## Verify

- A membership change reaches `topo_ch` only after it has been stable for `stabilization_ms`, and `MeshTopology.epoch` moves once per committed change.
- With `require_mtls: true`, an unverified candidate is not in the committed topology.
- After a takeover, the old owner answers a refusal from `failover_ledger_check_self_fence` and writes nothing.
- A message that fails `poison_threshold` times produces exactly one `DlqQuarantineRecord`, and `sup_verify_audit_frame` accepts its frame.
- `sup_cfg_default` values are the ones you expect: 5 restarts, threshold 3, backoff 10 ms to 2000 ms.

## Rollback

- Drain a pod with `failover_graceful_drain` before removing it from the service, so its slots move while it can still answer.
- Stop the discovery loop by signalling `stop_ch`; the last committed topology stays in the state buffer.
- Drain the DLQ channel before stopping a pod: records in a channel that is dropped are lost.

## Not on this version

- No Kubernetes manifest, headless service, horizontal autoscaler or disruption budget is in the repository; the operator writes them, and nothing in `std` scales a deployment.
- No metric exporter for mesh membership or slot ownership.
- No persistent dead-letter store and no replay command: the DLQ is a channel of records.
- No resolver: the discovery loop sends its queries on `dns_port` and the application answers them.
- The poll waits on its reply channels; the deadline is the application's, not a parameter of `disc_poll_once`.

## See also

- [std/actor_mesh](../spec/STD_ACTOR_MESH.md)
- [std/tls](../spec/STD_TLS.md)
- [std/acl](../spec/STD_ACL.md)
