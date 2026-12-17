use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "landnav", version, about = "Rust landnav map pipeline")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Prepare DEM and OSM data for an area.
    Prep {
        area: String,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        skip_osm: bool,
    },
    /// Build a RustGIS project from an area config and prepared data.
    Build {
        area: String,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        cmds_out: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Generate prong declination diagrams.
    Declination {
        /// Area slug(s); all configs with declination values when omitted.
        #[arg(long = "area")]
        areas: Vec<String>,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Audit saved RustGIS projects against the cartographic checklist.
    Verify {
        /// Optional slugs; omit to audit every configured sheet.
        areas: Vec<String>,
    },
    /// Regression checks for command streams and rebuilt projects.
    VerifyPipeline {
        #[arg(long)]
        commands: bool,
        #[arg(long)]
        area: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long)]
        reference: Option<PathBuf>,
    },
    /// Regenerate a golden command fixture for one area.
    Fixture {
        area: String,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Export a saved project's embedded vectors and DEM for an offline rebuild.
    Materialize {
        area: String,
        reference: PathBuf,
        target: PathBuf,
    },
    /// Fetch an ArcGIS FeatureServer/MapServer layer as GeoJSON for a bbox.
    #[command(allow_negative_numbers = true)]
    FetchArcgis {
        url: String,
        w: f64,
        s: f64,
        e: f64,
        n: f64,
        out: PathBuf,
    },
    /// Prepare the optional U.S. Census Statistical Grid housing layer.
    CensusGrid {
        area: String,
        #[arg(long)]
        data_dir: Option<PathBuf>,
        #[arg(long)]
        cache_dir: Option<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Prep {
            area,
            data_dir,
            skip_osm,
        } => landnav::prep::prep(&area, data_dir.as_deref(), skip_osm)?,
        Commands::Build {
            area,
            data_dir,
            project,
            cmds_out,
            dry_run,
        } => {
            landnav::build::build(
                &area,
                data_dir.as_deref(),
                project.as_deref(),
                cmds_out.as_deref(),
                dry_run,
            )?;
        }
        Commands::Declination { areas, out } => {
            landnav::declination::run(&areas, out.as_deref())?;
        }
        Commands::Verify { areas } => {
            if !landnav::verify::verify_sheets(&areas)? {
                std::process::exit(1);
            }
        }
        Commands::VerifyPipeline {
            commands,
            area,
            project,
            reference,
        } => {
            let ok = if commands {
                landnav::verify::verify_pipeline_commands()?
            } else if let (Some(area), Some(project)) = (area, project) {
                landnav::verify::verify_pipeline_project(&area, &project, reference.as_deref())?
            } else {
                anyhow::bail!("use --commands, or --area and --project");
            };
            if !ok {
                std::process::exit(1);
            }
        }
        Commands::Fixture { area, out } => {
            landnav::verify::write_fixture(&area, out.as_deref())?;
        }
        Commands::Materialize {
            area,
            reference,
            target,
        } => {
            landnav::materialize::materialize(&area, &reference, &target)?;
        }
        Commands::FetchArcgis {
            url,
            w,
            s,
            e,
            n,
            out,
        } => {
            landnav::arcgis::fetch_arcgis(&url, w, s, e, n, &out)?;
        }
        Commands::CensusGrid {
            area,
            data_dir,
            cache_dir,
        } => {
            landnav::census::prepare_area(&area, data_dir.as_deref(), cache_dir.as_deref())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fetch_arcgis_accepts_negative_bbox() {
        let cli = Cli::try_parse_from([
            "landnav",
            "fetch-arcgis",
            "https://example.test/FeatureServer/0",
            "-104.787",
            "44.532",
            "-104.648",
            "44.649",
            "/tmp/out.geojson",
        ])
        .unwrap();
        match cli.command {
            Commands::FetchArcgis { w, s, e, n, .. } => {
                assert_eq!((w, s, e, n), (-104.787, 44.532, -104.648, 44.649));
            }
            _ => panic!("expected fetch-arcgis command"),
        }
    }
}
