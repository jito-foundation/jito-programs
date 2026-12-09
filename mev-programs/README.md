# jito-programs
This repository holds a set of programs necessary for MEV revenue sharing.

## tip-payment
This program owns the PDAs and contains the instructions necessary to enable validator tips. 
There are multiple PDAs that searchers may tip, this is to enable a greater degree of concurrency.
The validator workflow is as follows for every slot:
- Searchers submit bundles and include an instruction or transaction that funds one of the many tip payment PDAs
(note that these PDAs should not be mixed up with the tip distribution account PDA).
- Upon receiving the first bundle for the slot, the validator fetches the current configured tip receiver set on this program.
- If the tip receiver is not equal to the validator's tip distribution account PDA (owned by the tip-distribution program),
then invoke the `change_tip_receiver` instruction, supplying the validator's tip distribution account PDA.
- The `change_tip_receiver` instruction transfers the tips out of all the tip payment PDAs to the previously configured receiver
before setting the new validator as the receiver.

## tip-distribution
This program is responsible for distributing MEV to the rest of the network and functions similarly airdrops, leveraging
the use of merkle trees. Workflow:
- Every epoch validators initialize a tip distribution account. These PDAs are derived from the validator's vote account and given epoch.
Another way to think about these accounts is in terms of MEV buckets scoped per validator per epoch. All lamports in these accounts
are considered MEV earned by the PDAs corresponding validator for the epoch.
- Upon initialization of their respective accounts, validators specify an authority that has the power to generate a merkle root and upload it.
The merkle roots are what is used to determine what portion of the MEV in the bucket stakers are entitled to.
- Once the epoch comes to a close the merkle root authority is able to generate a merkle root and upload it.
[Here](https://github.com/jito-foundation/jito-solana/tree/master/tip-distributor) is an example of what that workflow could look like.
- Claimants/Stakers then have up to some configured number of epochs to claim their share of the MEV across all buckets.

### tip-distribution-cli
A CLI for inspecting tip-distribution accounts and sending a few of the program's instructions.
Every subcommand accepts the global `--rpc-url` (default `http://localhost:8899`) and `--program-id`
(default `4R3gSG8BpU4t19KYj8CfnbtRpnT8gtk4dvTHxVRwc2r7`) flags.

```bash
cargo run -p tip-distribution-cli -- --help
```

#### initialize-validator-payout-config
Creates the validator's `ValidatorPayoutConfig` PDA, copying `merkle_root_upload_authority` and
`validator_commission_bps` from an existing tip distribution account owned by the same validator.
The source account is resolved automatically: the CLI reads the current epoch from the RPC and
picks the validator's tip distribution account for that epoch, falling back to the previous epoch
if it doesn't exist yet. Those are the only two epochs the program accepts, so if neither account
exists the command fails before sending a transaction.
Anyone may pay the rent; the validator does not need to sign.

```bash
cargo run -p tip-distribution-cli -- \
  --rpc-url https://api.mainnet-beta.solana.com \
  initialize-validator-payout-config \
  --payer-keypair-path ~/.config/solana/id.json \
  --vote-account <VALIDATOR_VOTE_ACCOUNT>
```

#### initialize-validator-payout-configs
Bulk version of the above. Fetches every tip distribution account created in `--epoch`
(defaults to the previous epoch), skips the validators that already have a payout config, and
initializes the rest in batched transactions. Re-running the command only creates what is still
missing, so it is safe to retry after a partial failure.

```bash
# Preview first
cargo run -p tip-distribution-cli -- \
  --rpc-url https://api.mainnet-beta.solana.com \
  initialize-validator-payout-configs \
  --payer-keypair-path ~/.config/solana/id.json \
  --dry-run

# Then send
cargo run -p tip-distribution-cli -- \
  --rpc-url https://api.mainnet-beta.solana.com \
  initialize-validator-payout-configs \
  --payer-keypair-path ~/.config/solana/id.json \
  --batch-size 5
```

Notes:
- `--batch-size` (default `5`) controls how many configs are created per transaction. Each one
  allocates an account, so raising it too far will exceed the transaction size or compute limit.
- The payer funds the rent for every account it creates; make sure it holds enough SOL.
- Failed batches are reported with their vote accounts and the command exits non-zero, but the
  remaining batches still run.
- This command uses `getProgramAccounts`, which many public RPC endpoints rate-limit or disable.
  A dedicated RPC provider is recommended.

#### get-validator-payout-config
Prints the validator's `ValidatorPayoutConfig`.

```bash
cargo run -p tip-distribution-cli -- \
  --rpc-url https://api.mainnet-beta.solana.com \
  get-validator-payout-config \
  --vote-account <VALIDATOR_VOTE_ACCOUNT>
```

## jito-protecc
Simple on-chain program that's meant to wrap the inner transactions of a bundle (inner instructions of a transaction), aborting should the signer's lamports change negatively.

## Deployments
The `master` branch may not always be what's deployed on-chain, instead the `deployed/tip-payment` and `deployed/tip-distribution`
branches designate what's actually deployed on-chain for the individual programs.

## Gitflow
All PRs shall be made against master. Upon merge make sure to cherry-pick the new commits to the `submodule` branch.
The `jito-solana` client declares this branch as a submodule dependency in order to interact with the two programs.
Once code is deployed make sure to cherry-pick the appropriate commits to the programs' repsective `deployed/*` branches.
