use std::path::Path;

use clap::Parser;
use clap::Subcommand;
use codex_core::offload_models::ensure_swissai_key_file;
use codex_core::offload_models::list_offload_models;
use codex_core::offload_models::select_offload_model;

#[derive(Debug, Parser)]
pub(crate) struct OffloadModelCli {
    #[command(subcommand)]
    subcommand: OffloadModelSubcommand,
}

#[derive(Debug, Subcommand)]
enum OffloadModelSubcommand {
    /// Show the available offload models and the current selection.
    List,
    /// Select a model by its ID. Use "configured" for the provider in config.toml.
    Select { id: String },
    /// Create the SwissAI API key file if needed and print its path.
    KeyFile,
}

impl OffloadModelCli {
    pub(crate) fn run(self, codex_home: &Path) -> anyhow::Result<()> {
        match self.subcommand {
            OffloadModelSubcommand::List => {
                let catalog = list_offload_models(codex_home)?;
                for model in catalog.models {
                    let selected = if model.id == catalog.selected {
                        "*"
                    } else {
                        " "
                    };
                    let backend = model
                        .backend
                        .map_or_else(String::new, |name| format!(" ({name})"));
                    println!("{selected} {:24} {}{backend}", model.id, model.label);
                }
            }
            OffloadModelSubcommand::Select { id } => {
                select_offload_model(codex_home, &id)?;
                println!("Hydex offload model set to {id}.");
            }
            OffloadModelSubcommand::KeyFile => {
                println!("{}", ensure_swissai_key_file(codex_home)?.display());
            }
        }
        Ok(())
    }
}
