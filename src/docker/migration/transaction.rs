use super::*;
fn directory(ctx: &Context) -> PathBuf {
    ctx.paths.state_dir.join("migrations")
}
fn marker(ctx: &Context, id: &str) -> PathBuf {
    directory(ctx).join(format!("{id}.pending"))
}
fn backup_root(ctx: &Context, id: &str) -> PathBuf {
    ctx.paths.state_dir.join("backups").join(id)
}
pub(in crate::docker) fn pending(ctx: &Context) -> AppResult<BTreeSet<String>> {
    let mut ids = BTreeSet::new();
    let path = directory(ctx);
    if input::exists(&path)? {
        input::trusted(&path, true)?;
        for entry in fs::read_dir(path)? {
            let name = entry?.file_name();
            if let Some(id) = name.to_str().and_then(|s| s.strip_suffix(".pending")) {
                checked_id(id)?;
                ids.insert(id.to_owned());
            }
        }
    }
    Ok(ids)
}
pub(crate) fn guard(ctx: &Context) -> AppResult<()> {
    if let Some(id) = pending(ctx)?.first() {
        return Err(Error::blocked(format!(
            "Migration interrupted. Review sudo foreman docker stack rollback {id}"
        )));
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct Record {
    original: Enrollment,
    target: Enrollment,
    earlier: Option<Enrollment>,
    fingerprint: String,
    images: BTreeMap<String, String>,
    replicas: BTreeMap<String, usize>,
    mounts: BTreeMap<String, BTreeSet<String>>,
    created: DateTime<Utc>,
}
fn mounts(live: &[Container], e: &Enrollment) -> AppResult<BTreeMap<String, BTreeSet<String>>> {
    let mut by_service = BTreeMap::new();
    let resources = input::resource_files(e)?;
    for c in live {
        let name = c
            .service()
            .ok_or_else(|| Error::blocked("Missing service identity"))?;
        let mut result = BTreeSet::new();
        for mount in c.mounts() {
            let path = Path::new(&mount.source);
            let source = if mount.kind == "volume" {
                mount.name.clone()
            } else if resources.contains(path) && path.starts_with(&e.workdir) && path != e.workdir
            {
                format!("input/{}", files::relative(e, path)?.display())
            } else {
                mount.source.clone()
            };
            result.insert(digest(&(
                &mount.kind,
                source,
                &mount.destination,
                mount.writable,
            ))?);
        }
        if by_service
            .insert(name.to_owned(), result.clone())
            .is_some_and(|old| old != result)
        {
            return Err(Error::blocked("Service replicas use different mounts"));
        }
    }
    Ok(by_service)
}

fn save(ctx: &Context, e: &Enrollment) -> AppResult<()> {
    e.policy.validate()?;
    let contents =
        toml::to_string_pretty(e).map_err(|_| Error::failed("Cannot encode Docker enrollment"))?;
    store::atomic_write(
        &enrollment_path(ctx, &e.project),
        contents.as_bytes(),
        0o644,
    )
}
fn deploy(ctx: &Context, engine: &Engine, record: &Record, e: &Enrollment) -> AppResult<()> {
    for (reference, id) in &record.images {
        if engine.image(reference)?.id != *id {
            return Err(Error::blocked(
                "Local image identity changed. Restore the original image tag first",
            ));
        }
    }
    let began = Utc::now();
    let mut args = e.compose_args([
        "up",
        "--detach",
        "--no-build",
        "--pull",
        "never",
        "--force-recreate",
        "--no-deps",
    ]);
    let scales = record
        .replicas
        .iter()
        .map(|(s, n)| format!("{s}={n}"))
        .collect::<Vec<_>>();
    for scale in &scales {
        args.extend(["--scale", scale])
    }
    args.extend(record.replicas.keys().map(String::as_str));
    engine.run(&args, 300, "Compose recreation failed")?;
    let deadline = Instant::now() + Duration::from_secs(ctx.config.compose.health_timeout);
    let mut stable = None;
    let mut identity = BTreeSet::new();
    let policy = Policy {
        expected: record.replicas.clone(),
        ..Default::default()
    };
    while Instant::now() < deadline && !process::interrupted() {
        let Ok(live) = engine.containers(Some(&e.project), true, 25) else {
            stable = None;
            std::thread::sleep(Duration::from_secs(1));
            continue;
        };
        let ids = live.iter().map(|c| c.id.clone()).collect();
        if identity != ids {
            stable = None;
            identity = ids
        }
        if e.matches(&live)
            && !health::observe(&policy, &live, false).unhealthy()
            && live.iter().all(|c| {
                c.restart_count == 0 && record.images.get(c.reference()) == Some(&c.image_id)
            })
        {
            if stable.get_or_insert_with(Instant::now).elapsed().as_secs()
                >= ctx.config.compose.settle
            {
                if mounts(&live, e)? != record.mounts
                    || engine.oom_events(began, Utc::now(), &e.project)?
                {
                    return Err(Error::failed(
                        "Mount identity changed or a service ran out of memory",
                    ));
                }
                update::check_drift(engine, e, &live)?;
                return Ok(());
            }
        } else {
            stable = None
        }
        std::thread::sleep(Duration::from_secs(1))
    }
    Err(Error::failed(
        "Services did not settle with their original images and expected health",
    ))
}

fn restore(ctx: &Context, r: &mut Record) -> AppResult<()> {
    let e = &mut r.original;
    e.apply_input_policy(ctx);
    if files::collect(e)?.hash() != r.fingerprint {
        return Err(Error::blocked(
            "Original deployment inputs changed. Restore the protected backup before retrying",
        ));
    }
    let engine = Engine::new(e.registry(ctx))?.with_budget(2400);
    let live = engine.containers(Some(&e.project), true, 25)?;
    for c in &live {
        if !(e.matches(std::slice::from_ref(c)) || r.target.matches(std::slice::from_ref(c))) {
            return Err(Error::blocked("Another deployment uses this project ID"));
        }
    }
    deploy(ctx, &engine, r, &r.original)?;
    match &r.earlier {
        Some(old) => save(ctx, old)?,
        None => store::remove(&enrollment_path(ctx, &r.original.project))?,
    }
    store::remove(&marker(ctx, &r.original.project))?;
    if r.target.policy.notify
        && let Err(err) = notify::stack(ctx, &r.original.project, notify::Kind::MigrationRolledBack)
    {
        ctx.err.warn(&err.message)
    }
    Ok(())
}

fn rotate(ctx: &Context, id: &str) -> AppResult<()> {
    let mut backups = vec![];
    for item in fs::read_dir(backup_root(ctx, id))? {
        let path = item?.path();
        if path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("migration-") && n[10..].parse::<i64>().is_ok())
            && path.join("record.json").is_file()
        {
            input::trusted(&path, true)?;
            backups.push(path)
        }
    }
    backups.sort();
    for old in backups.iter().rev().skip(5) {
        fs::remove_dir_all(old)?
    }
    Ok(())
}

pub(super) fn apply(ctx: &Context, r: &Review) -> AppResult<Report> {
    let id = &r.source.project;
    let mut target = r.target()?;
    if !r.choices.managed {
        save(ctx, &target)?;
        return Ok(Report::new(
            Outcome::Completed,
            format!("{id} enrolled in place · check only"),
        ));
    }
    let engine = Engine::new(target.registry(ctx))?.with_budget(2400);
    let parent = r.destination.parent().unwrap();
    files::ensure_dir(parent, 0o750)?;
    fs::DirBuilder::new().mode(0o750).create(&r.destination)?;
    if crate::is_root() {
        std::os::unix::fs::chown(&r.destination, Some(0), Some(0))?;
    }
    fs::set_permissions(&r.destination, fs::Permissions::from_mode(0o750))?;
    let stage = (|| -> AppResult<Record> {
        r.files.write(&r.destination, Some(&files::overlay(r)?))?;
        target.observed_inputs = input::audit(&target)?;
        target.policy.integrity = Some(files::collect(&target)?.hash().into());
        target.policy.validate()?;
        files::validate_copy(r, &target, &engine)?;
        let current = engine.containers(Some(id), true, 25)?;
        if current.iter().map(|c| &c.id).collect::<BTreeSet<_>>()
            != r.live.iter().map(|c| &c.id).collect()
            || current.iter().any(|c| c.problem().is_some())
            || files::collect(&r.source)?.hash() != r.files.hash()
        {
            return Err(Error::blocked("Deployment changed during staging"));
        }
        Ok(Record {
            original: r.source.clone(),
            target: target.clone(),
            earlier: r.previous.clone(),
            fingerprint: r.files.hash().into(),
            images: r
                .live
                .iter()
                .map(|c| (c.reference().into(), c.image_id.clone()))
                .collect(),
            replicas: health::inventory(&r.live),
            mounts: mounts(&r.live, &r.source)?,
            created: Utc::now(),
        })
    })();
    let mut record = match stage {
        Ok(record) => record,
        Err(error) => {
            fs::remove_dir_all(&r.destination)?;
            return Err(error);
        }
    };
    let name = format!("migration-{}", record.created.timestamp_micros());
    let backup = backup_root(ctx, id).join(&name);
    files::ensure_dir(&backup, 0o700)?;
    r.files.write(&backup.join("inputs"), None)?;
    store::atomic_write(
        &backup.join("record.json"),
        &serde_json::to_vec(&record)?,
        0o600,
    )?;
    let journal = marker(ctx, id);
    store::atomic_write(&journal, name.as_bytes(), 0o600)?;
    let cutover = deploy(ctx, &engine, &record, &target).and_then(|_| save(ctx, &target));
    if let Err(error) = cutover {
        return match restore(ctx, &mut record) {
            Ok(()) => Err(Error::failed(format!(
                "{}. Restored the previous deployment. Managed copy retained at {}",
                error.message,
                target.workdir.display()
            ))),
            Err(err) => Err(Error::failed(format!(
                "{}. Recovery pending. {}. Review sudo foreman docker stack rollback {id}",
                error.message, err.message
            ))),
        };
    }
    store::atomic_write(
        &directory(ctx).join(format!("{id}.latest")),
        name.as_bytes(),
        0o600,
    )?;
    store::remove(&journal)?;
    if let Err(err) = rotate(ctx, id) {
        ctx.err.warn(&err.message)
    }
    Ok(Report::new(
        Outcome::Completed,
        format!(
            "{id} managed · replicas verified · {} · backup {}",
            r.live.len(),
            backup.display()
        ),
    )
    .detail(target))
}

pub(in crate::docker) fn rollback(
    ctx: &Context,
    id: &str,
    confirm: Option<String>,
) -> AppResult<Report> {
    crate::require_root()?;
    checked_id(id)?;
    let _lock = if confirm.is_some() {
        Some(store::lock(&ctx.paths.lock)?)
    } else {
        None
    };
    let journal = marker(ctx, id);
    let recovering = input::exists(&journal)?;
    let path = if recovering {
        journal.clone()
    } else {
        directory(ctx).join(format!("{id}.latest"))
    };
    let name =
        store::read(&path)?.ok_or_else(|| Error::blocked("No managed migration to roll back"))?;
    if !name.starts_with("migration-") || name[10..].parse::<i64>().is_err() {
        return Err(Error::invalid("Invalid migration marker"));
    }
    let backup = backup_root(ctx, id).join(&name);
    input::trusted(&backup, true)?;
    let mut record: Record = store::read_json(&backup.join("record.json"))?
        .ok_or_else(|| Error::blocked("Missing migration backup"))?;
    if record.original.project != id
        || record.target.project != id
        || update::load(ctx, id)?.recovery.is_some()
    {
        return Err(Error::blocked(
            "Recovery identity conflict or unresolved image rollback",
        ));
    }
    if !recovering {
        guard(ctx)?;
        if !get(ctx, id)?.is_some_and(|e| {
            e.policy.managed && e.policy.integrity == record.target.policy.integrity
        }) {
            return Err(Error::blocked("Managed enrollment changed or was removed"));
        }
        verify_integrity(&record.target)?;
    }
    Walk(ctx.out).step(
        "Restore deployment",
        [
            format!("Stack ID · {id}"),
            format!("Original · {}", record.original.workdir.display()),
            format!("Backup · {}", backup.display()),
            "Recreates containers. Data volumes and the managed copy are retained.".into(),
        ],
    );
    record.original.apply_input_policy(ctx);
    if files::collect(&record.original)?.hash() != record.fingerprint {
        return Err(Error::blocked(format!(
            "Original deployment inputs changed. Restore the protected backup at {} before retrying",
            backup.join("inputs").display()
        )));
    }
    let engine = Engine::new(record.original.registry(ctx))?;
    for (reference, image) in &record.images {
        if engine.image(reference)?.id != *image {
            return Err(Error::blocked(
                "Restore original image tags before rollback",
            ));
        }
    }
    let Some(value) = confirm else {
        return Ok(Report::new(
            Outcome::Unchanged,
            format!(
                "Review only. To restore run sudo foreman docker stack rollback {id} --confirm {id}"
            ),
        ));
    };
    if value != id {
        return Err(Error::blocked("Confirmation must match the stack ID"));
    }
    cycle::reject_pending(ctx)?;
    if !recovering {
        store::atomic_write(&journal, name.as_bytes(), 0o600)?;
    }
    restore(ctx, &mut record)?;
    Ok(Report::new(
        Outcome::Completed,
        format!("Restored original deployment for {id}"),
    ))
}
