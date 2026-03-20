# can_recvmmsg_test

This project is a small Rust test program for validating batched CAN frame reception with `recvmmsg(2)` on Linux SocketCAN.

## What it tests

The test verifies that:

- a CAN RAW socket can receive multiple frames in one `recvmmsg` call
- each received frame has the expected CAN ID, DLC, and payload
- each received message includes a kernel timestamp via `SO_TIMESTAMPNS`
- per-batch and per-frame debug output is printed during the test run

## Requirements

This project is intended to run on Linux.

Before running the test, make sure the following are available:

- a pre-configured and active `vcan0` interface
- the `cangen` tool from `can-utils`
- permissions required to use the configured CAN interface in the current environment

Example check:

```bash
ip link show vcan0
which cangen
```

## Example: create vcan0

If `vcan0` does not exist yet, you can create it with the following commands:

```bash
sudo modprobe vcan
sudo ip link add dev vcan0 type vcan
sudo ip link set up vcan0
```

Verify that the interface is present and up:

```bash
ip link show vcan0
```

If you no longer need it, you can remove it with:

```bash
sudo ip link delete vcan0
```

## Running the test

Run the test suite with output enabled:

```bash
cargo test -- --nocapture
```

This command is important because the test prints per-batch and per-frame details, including:

- batch size
- timestamp for each received frame
- CAN ID
- DLC
- payload bytes

## Notes

- The test assumes `vcan0` already exists. It does not create the interface automatically.
- If `vcan0` is missing, the test will fail when resolving the interface index.
- If you are running inside a container or network namespace, `vcan0` must exist in that same namespace.
