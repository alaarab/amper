export let speed = 2.0;
let mode = "patrol";
let cooldown = false;
fn ready() { connect("recover", "recover"); }
fn recover() { cooldown = false; }
fn attack() {
    if !cooldown {
        emit("hit");
        cooldown = true;
        timer(30, "recover");
    }
}
fn physics_process(dt) {
    mode = "patrol";
    let dx = if tick % 120 < 60 { speed } else { -speed };
    for target in query("Player") {
        let gap = target.position.x - actor.position.x;
        if abs(gap) < 1.0 {
            mode = "attack";
            dx = 0.0;
            attack!();
            break;
        }
        if abs(gap) < 6.0 {
            mode = "chase";
            dx = if gap < 0.0 { -speed } else { speed };
        }
    }
    play(mode);
    translate(Vec3(dx * dt, 0.0, 0.0));
}
