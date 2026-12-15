use anchor_lang::{AccountDeserialize, AccountSerialize, InstructionData, ToAccountMetas};
use jito_tip_distribution::{
    state::{Config, TipDistributionAccount, ValidatorPayoutConfig},
    ErrorCode,
};
use solana_program_test::{ProgramTest, ProgramTestContext};
use solana_sdk::{
    account::Account,
    clock::Clock,
    instruction::{Instruction, InstructionError},
    pubkey,
    pubkey::Pubkey,
    signature::{Keypair, Signer},
    signer::keypair::keypair_from_seed,
    transaction::{Transaction, TransactionError},
};
use solana_sdk_ids::{system_program, vote};

/// CI runs this against the `mainnet` build (`cargo build-sbf --features mainnet`).
const PROGRAM_ID: Pubkey = pubkey!("4R3gSG8BpU4t19KYj8CfnbtRpnT8gtk4dvTHxVRwc2r7");

/// node = new identity (seed 2), authorized voters {700: old (seed 1), 702: new}.
const VOTE_ACCOUNT: &[u8] =
    include_bytes!("../../vote-state/tests/fixtures/vote-account-rotation.bin");

async fn send(
    ctx: &mut ProgramTestContext,
    ix: Instruction,
    signer: &Keypair,
) -> Result<u64, TransactionError> {
    let blockhash = ctx.get_new_latest_blockhash().await.unwrap();
    let tx =
        Transaction::new_signed_with_payer(&[ix], Some(&signer.pubkey()), &[signer], blockhash);
    let result = ctx
        .banks_client
        .process_transaction_with_metadata(tx)
        .await
        .unwrap();
    result
        .result
        .map(|()| result.metadata.unwrap().compute_units_consumed)
}

fn payout_config_pda(vote: &Pubkey) -> Pubkey {
    Pubkey::find_program_address(&[ValidatorPayoutConfig::SEED, vote.as_ref()], &PROGRAM_ID).0
}

/// How a caller supplies (or doesn't supply) the optional `validator_payout_config`.
#[derive(Clone, Copy, PartialEq)]
enum PayoutConfig {
    Supplied,
    /// A client that predates the account stops the list early.
    Truncated,
    /// Anchor's TS client pads the slot with the program ID instead.
    ProgramIdPlaceholder,
}

async fn init_tda(
    ctx: &mut ProgramTestContext,
    vote: &Pubkey,
    signer: &Keypair,
    epoch: u64,
) -> Result<u64, TransactionError> {
    init_tda_inner(ctx, vote, signer, epoch, PayoutConfig::Supplied, 1000).await
}

async fn init_tda_inner(
    ctx: &mut ProgramTestContext,
    vote: &Pubkey,
    signer: &Keypair,
    epoch: u64,
    payout_config: PayoutConfig,
    validator_commission_bps: u16,
) -> Result<u64, TransactionError> {
    let mut clock: Clock = ctx.banks_client.get_sysvar().await.unwrap();
    clock.epoch = epoch;
    ctx.set_sysvar(&clock);
    let (tda, bump) = Pubkey::find_program_address(
        &[
            TipDistributionAccount::SEED,
            vote.as_ref(),
            &epoch.to_le_bytes(),
        ],
        &PROGRAM_ID,
    );
    let mut accounts = jito_tip_distribution::accounts::InitializeTipDistributionAccount {
        config: Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID).0,
        tip_distribution_account: tda,
        validator_vote_account: *vote,
        validator_payout_config: match payout_config {
            PayoutConfig::Supplied => Some(payout_config_pda(vote)),
            _ => None,
        },
        signer: signer.pubkey(),
        system_program: system_program::id(),
    }
    .to_account_metas(None);
    match payout_config {
        PayoutConfig::Supplied => {}
        PayoutConfig::Truncated => {
            accounts.pop();
        }
        PayoutConfig::ProgramIdPlaceholder => {
            accounts.last_mut().unwrap().pubkey = PROGRAM_ID;
        }
    }
    let ix = Instruction {
        program_id: PROGRAM_ID,
        accounts,
        data: jito_tip_distribution::instruction::InitializeTipDistributionAccount {
            merkle_root_upload_authority: Pubkey::new_unique(),
            validator_commission_bps,
            bump,
        }
        .data(),
    };
    send(ctx, ix, signer).await
}

struct Setup {
    ctx: ProgramTestContext,
    vote: Pubkey,
    /// Node identity before the rotation; the authorized voter through epoch 701.
    old: Keypair,
    /// Node identity after the rotation; the authorized voter from epoch 702 on.
    new: Keypair,
    /// Neither the node identity nor a recent authorized voter.
    other: Keypair,
    /// The upload authority stored in the payout config, when one was created.
    upload_authority: Option<Pubkey>,
}

/// Boots the program with an initialized [Config] and, if `with_payout_config`, a
/// [ValidatorPayoutConfig] for `vote`.
async fn setup(with_payout_config: bool) -> Setup {
    let old = keypair_from_seed(&[1; 32]).unwrap();
    let new = keypair_from_seed(&[2; 32]).unwrap();
    let (other, vote) = (Keypair::new(), Pubkey::new_unique());

    let mut test = ProgramTest::new("jito_tip_distribution", PROGRAM_ID, None);
    test.add_account(
        vote,
        Account {
            lamports: 1_000_000_000,
            data: VOTE_ACCOUNT.to_vec(),
            owner: vote::id(),
            ..Account::default()
        },
    );
    for key in [&old, &new, &other] {
        test.add_account(
            key.pubkey(),
            Account::new(1_000_000_000, 0, &system_program::id()),
        );
    }

    let upload_authority = with_payout_config.then(|| {
        let (payout_config, payout_config_bump) = Pubkey::find_program_address(
            &[ValidatorPayoutConfig::SEED, vote.as_ref()],
            &PROGRAM_ID,
        );
        let upload_authority = Pubkey::new_unique();
        let mut payout_config_data = Vec::with_capacity(ValidatorPayoutConfig::SIZE);
        ValidatorPayoutConfig {
            validator_vote_account: vote,
            merkle_root_upload_authority: upload_authority,
            validator_commission_bps: 1000,
            bump: payout_config_bump,
        }
        .try_serialize(&mut payout_config_data)
        .unwrap();
        payout_config_data.resize(ValidatorPayoutConfig::SIZE, 0);
        test.add_account(
            payout_config,
            Account {
                lamports: 1_000_000_000,
                data: payout_config_data,
                owner: PROGRAM_ID,
                ..Account::default()
            },
        );
        upload_authority
    });

    let mut ctx = test.start_with_context().await;

    let payer = ctx.payer.insecure_clone();
    let (config, bump) = Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID);
    let ix = Instruction {
        program_id: PROGRAM_ID,
        accounts: jito_tip_distribution::accounts::Initialize {
            config,
            system_program: system_program::id(),
            initializer: payer.pubkey(),
        }
        .to_account_metas(None),
        data: jito_tip_distribution::instruction::Initialize {
            authority: payer.pubkey(),
            expired_funds_account: payer.pubkey(),
            num_epochs_valid: 10,
            max_validator_commission_bps: 10_000,
            bump,
        }
        .data(),
    };
    send(&mut ctx, ix, &payer).await.unwrap();

    Setup {
        ctx,
        vote,
        old,
        new,
        other,
        upload_authority,
    }
}

#[tokio::test]
async fn test_init_tip_distribution_account_during_identity_rotation() {
    let Setup {
        mut ctx,
        vote,
        old,
        new,
        other,
        ..
    } = setup(true).await;

    let unauthorized = Err(TransactionError::InstructionError(
        0,
        InstructionError::Custom(6000 + ErrorCode::Unauthorized as u32),
    ));
    // 701: node = new, voter = old. The old identity is still the scheduled leader.
    assert_eq!(init_tda(&mut ctx, &vote, &other, 701).await, unauthorized);
    let voter_cu = init_tda(&mut ctx, &vote, &old, 701).await.unwrap();
    // 702: voter = new, previous epoch's voter = old.
    init_tda(&mut ctx, &vote, &old, 702).await.unwrap();
    // 703: old is no longer a recent voter. The node identity always works.
    assert_eq!(init_tda(&mut ctx, &vote, &old, 703).await, unauthorized);
    let node_cu = init_tda(&mut ctx, &vote, &new, 703).await.unwrap();
    println!("compute units: node identity {node_cu}, authorized voter {voter_cu}");
}

/// Reads the payout terms off the TDA at `epoch`.
async fn tda_payout_terms(
    ctx: &mut ProgramTestContext,
    vote: &Pubkey,
    epoch: u64,
) -> (Pubkey, u16) {
    let tda = Pubkey::find_program_address(
        &[
            TipDistributionAccount::SEED,
            vote.as_ref(),
            &epoch.to_le_bytes(),
        ],
        &PROGRAM_ID,
    )
    .0;
    let account = ctx.banks_client.get_account(tda).await.unwrap().unwrap();
    let tda = TipDistributionAccount::try_deserialize(&mut account.data.as_slice()).unwrap();
    (
        tda.merkle_root_upload_authority,
        tda.validator_commission_bps,
    )
}

/// A validator that hasn't updated its client yet still sends the pre-payout-config account
/// list. The trailing optional account is simply absent and the instruction args supply the
/// payout terms, exactly as before the config existed.
#[tokio::test]
async fn test_init_tip_distribution_account_without_payout_config() {
    let Setup {
        mut ctx, vote, new, ..
    } = setup(false).await;

    // Both ways of omitting the account: stopping the list short, and Anchor's convention of
    // padding the slot with the program ID.
    for (epoch, payout_config) in [
        (703, PayoutConfig::Truncated),
        (704, PayoutConfig::ProgramIdPlaceholder),
    ] {
        init_tda_inner(&mut ctx, &vote, &new, epoch, payout_config, 1000)
            .await
            .unwrap();

        let (_, commission_bps) = tda_payout_terms(&mut ctx, &vote, epoch).await;
        assert_eq!(commission_bps, 1000);
    }
}

/// The commission cap still applies on the fallback path, so omitting the payout config is
/// not a way to set a commission the config account would have rejected.
#[tokio::test]
async fn test_commission_cap_enforced_without_payout_config() {
    let Setup {
        mut ctx, vote, new, ..
    } = setup(false).await;

    assert_eq!(
        init_tda_inner(&mut ctx, &vote, &new, 703, PayoutConfig::Truncated, 10_001).await,
        Err(TransactionError::InstructionError(
            0,
            InstructionError::Custom(6000 + ErrorCode::MaxValidatorCommissionFeeBpsExceeded as u32),
        )),
    );
}

/// The seed constraint still binds the account to the signing validator's vote account, so a
/// caller cannot substitute another validator's payout terms.
#[tokio::test]
async fn test_payout_config_must_match_vote_account() {
    let Setup {
        mut ctx, vote, new, ..
    } = setup(true).await;

    let mut clock: Clock = ctx.banks_client.get_sysvar().await.unwrap();
    clock.epoch = 703;
    ctx.set_sysvar(&clock);
    let (tda, bump) = Pubkey::find_program_address(
        &[
            TipDistributionAccount::SEED,
            vote.as_ref(),
            &703u64.to_le_bytes(),
        ],
        &PROGRAM_ID,
    );
    let ix = Instruction {
        program_id: PROGRAM_ID,
        accounts: jito_tip_distribution::accounts::InitializeTipDistributionAccount {
            config: Pubkey::find_program_address(&[Config::SEED], &PROGRAM_ID).0,
            tip_distribution_account: tda,
            validator_vote_account: vote,
            validator_payout_config: Some(payout_config_pda(&Pubkey::new_unique())),
            signer: new.pubkey(),
            system_program: system_program::id(),
        }
        .to_account_metas(None),
        data: jito_tip_distribution::instruction::InitializeTipDistributionAccount {
            merkle_root_upload_authority: Pubkey::new_unique(),
            validator_commission_bps: 1000,
            bump,
        }
        .data(),
    };

    assert!(send(&mut ctx, ix, &new).await.is_err());
}

/// Once the payout config exists it takes precedence: a stale client's args are ignored in
/// favor of the terms the validator committed on-chain.
#[tokio::test]
async fn test_payout_config_overrides_instruction_args() {
    let Setup {
        mut ctx,
        vote,
        new,
        upload_authority,
        ..
    } = setup(true).await;

    init_tda(&mut ctx, &vote, &new, 703).await.unwrap();

    // `init_tda` passes a fresh random upload authority in the args each call; the TDA must
    // carry the payout config's instead.
    let (tda_upload_authority, _) = tda_payout_terms(&mut ctx, &vote, 703).await;
    assert_eq!(Some(tda_upload_authority), upload_authority);
}
