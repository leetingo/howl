//! What an avatar, an icon, a chat picture or a game's picture shows, from
//! the core's image references: the picture once its file is on this device,
//! else the initial on its color, or a box of the picture's shape until it
//! comes.

use std::path::PathBuf;

use howl_client::{
    Channel, ChannelId, Color, Hash, ImageError, Img, ImgState, Member, Message, MessageImage,
    Server, ServerKey, Settings, UserId,
};
use nsh_core::picker::{PickRequest, PickedFile};

use crate::extensions::ExtensionRow;
use crate::language::Word;
use crate::{files, scene, strings, theme};

/// What the user chose an image for. A chat picture is a file the user
/// chose, which the core makes a picture of if it can: `files`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// This user's avatar on one server, or with `None` on every server
    /// without one of its own.
    Avatar(Option<ServerKey>),
    ServerIcon(ServerKey),
    ChannelIcon(ServerKey, ChannelId),
}

impl Target {
    /// What the system's picker asks for: one image.
    pub fn request(&self) -> PickRequest {
        files::pictures(1)
    }
}

/// An image's bytes, or why the app could not read them; the core reads
/// the bytes and says itself why it cannot use them.
pub type Chosen = Result<Vec<u8>, ImageError>;

/// The image the system's picker gave.
pub fn picked(files: Vec<PickedFile>) -> Vec<Chosen> {
    let read = files.into_iter().map(|f| Ok(f.data.bytes().to_vec()));
    read.take(1).collect()
}

/// What an avatar or an icon shows: the picture once its file is here;
/// without one, or while it is on its way, the initial on the color.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Face {
    pub picture: Option<PathBuf>,
    pub initial: String,
    pub color: Color,
}

impl Face {
    fn of(img: Option<&Img>, initial: String, color: Color) -> Face {
        let picture = match img.map(|i| &i.state) {
            Some(ImgState::Ready(path)) => Some(path.clone()),
            _ => None,
        };
        Face {
            picture,
            initial,
            color,
        }
    }
}

/// A place's initial: its first character. A person's follows
/// `scene::initial`, which knows the prefixes of names.
fn first(name: &str) -> String {
    name.chars()
        .next()
        .map_or(String::new(), |c| c.to_uppercase().collect())
}

pub fn member_face(m: &Member) -> Face {
    Face::of(m.avatar.as_ref(), scene::initial(&m.name), m.color)
}

/// This user's own avatar on `server`, or the global one with none: the
/// server's own avatar there, else the global one. The file is on this
/// device before the avatar becomes the setting. The color is the one
/// `server` gave; with none, or before the first join, the one this
/// user's key picks; the first until the core sends its settings.
pub fn my_face(settings: Option<&Settings>, server: Option<&Server>, name: &str) -> Face {
    let own = server.and_then(|s| s.avatar.as_ref());
    let global = settings.and_then(|s| s.avatar.as_ref());
    let by_key = || settings.map_or(Color::default(), |s| Color::of(&s.me.0));
    let color = server.and_then(|s| s.color).unwrap_or_else(by_key);
    Face::of(own.or(global), scene::initial(name), color)
}

/// The face beside a message on `server`: this user's own as `my_face`
/// shows it, another's as the room lists them, and for one not online the
/// initial on the color the message keeps.
pub fn author_face(m: &Message, settings: Option<&Settings>, server: Option<&Server>) -> Face {
    if let Some(settings) = settings.filter(|s| s.me == m.author) {
        return my_face(Some(settings), server, &m.name);
    }
    let room = server.and_then(|s| s.room.as_ref());
    let author = room.and_then(|r| r.members.iter().find(|x| x.id == m.author));
    match author {
        Some(a) => Face::of(a.avatar.as_ref(), scene::initial(&m.name), a.color),
        None => Face::of(None, scene::initial(&m.name), m.color),
    }
}

/// An extension's face on the 扩展 page and the members page: its
/// initial on the color its key picks, the color the server gives its
/// bot.
pub fn extension_face(row: &ExtensionRow) -> Face {
    bot_face(row.id, &row.name)
}

/// The face of bot `id` named `name` where the room does not list it, as
/// `extension_face`.
pub fn bot_face(id: UserId, name: &str) -> Face {
    Face::of(None, scene::initial(name), Color::of(&id.0))
}

/// The server's icon, else the initial of its label on the color its key
/// picks.
pub fn server_face(server: &Server) -> Face {
    let icon = server.room.as_ref().and_then(|r| r.icon.as_ref());
    Face::of(icon, first(&server.label), Color::of(&server.key.0))
}

/// A channel's icon, else its initial on a color from its name.
pub fn channel_face(channel: &Channel) -> Face {
    let by_name = Hash::of(channel.name.as_bytes());
    let initial = first(&channel.name);
    Face::of(channel.icon.as_ref(), initial, Color::of(&by_name.0))
}

/// What the box of a chat picture or of a game's picture shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shown {
    Picture(PathBuf),
    /// An empty box of the picture's shape, so nothing moves when it comes.
    Waiting,
    /// The server let go of it: `strings::IMAGE_EXPIRED` in the chat.
    Expired,
}

fn shown(img: &Img) -> Shown {
    match &img.state {
        ImgState::Ready(path) => Shown::Picture(path.clone()),
        ImgState::Loading => Shown::Waiting,
        ImgState::Gone => Shown::Expired,
    }
}

/// A game's icon or wide picture beside its name. `None`, for no box, where
/// the game has none or the server let go of it: the name says enough.
pub fn game_picture(img: Option<&Img>) -> Option<Shown> {
    img.map(shown).filter(|s| *s != Shown::Expired)
}

/// The thumbnail in the chat. The core fetches it while the chat shows.
pub fn thumbnail(image: &MessageImage) -> Shown {
    shown(&image.thumb)
}

/// The picture opened whole: the full one once here, and the thumbnail
/// until then. The core fetches the full one only on `Core::open_image`.
pub fn opened(image: &MessageImage) -> Shown {
    match (shown(&image.full), shown(&image.thumb)) {
        (Shown::Waiting, Shown::Picture(thumb)) => Shown::Picture(thumb),
        (full, _) => full,
    }
}

/// Whether a press opens the picture whole: while the server may still
/// have the full one. Its thumbnail may be gone while the full one stays,
/// as the server lets go of each by its own last use.
pub fn opens(image: &MessageImage) -> bool {
    image.full.state != ImgState::Gone
}

/// The size of a picture's box in the chat, in points: the picture's
/// shape within `PICTURE_MAX` a side, never above its own pixels, and at
/// least `PICTURE_MIN` on the short side, where the box crops the ends.
pub fn picture_box(image: &MessageImage) -> (f32, f32) {
    let (w, h) = (
        f32::from(image.width.max(1)),
        f32::from(image.height.max(1)),
    );
    let scale = (theme::PICTURE_MAX / w.max(h)).min(1.0);
    let side = |n: f32| {
        (n * scale)
            .clamp(theme::PICTURE_MIN, theme::PICTURE_MAX)
            .round()
    };
    (side(w), side(h))
}

/// The line that says why the core could not use an image the user chose.
pub fn bad_image_line(why: ImageError) -> Word {
    match why {
        ImageError::Unreadable => strings::IMAGE_UNREADABLE,
        ImageError::TooLarge | ImageError::FileTooLarge => strings::IMAGE_TOO_LARGE,
        ImageError::NotSaved => strings::IMAGE_NOT_SAVED,
    }
}

#[cfg(test)]
mod tests {
    use howl_client::{ServerKey, Status};

    use super::*;
    use crate::fixture;

    fn img(n: u8, state: ImgState) -> Img {
        Img {
            hash: Hash([n; 32]),
            state,
        }
    }

    fn ready(n: u8) -> Img {
        img(n, ImgState::Ready(path(n)))
    }

    fn path(n: u8) -> PathBuf {
        format!("/i/{n}.jpg").into()
    }

    fn picture(width: u16, height: u16, thumb: ImgState, full: ImgState) -> MessageImage {
        MessageImage {
            thumb: img(1, thumb),
            full: img(2, full),
            width,
            height,
        }
    }

    fn server() -> Server {
        Server {
            label: "hangzhou".into(),
            ..fixture::server(ServerKey([2; 32]), Status::Off, None)
        }
    }

    #[test]
    fn a_face_shows_the_picture_only_once_its_file_is_here() {
        let mut m = Member {
            name: "小周".into(),
            ..fixture::member(1, 1)
        };
        let initial = Face {
            picture: None,
            initial: "周".into(),
            color: m.color,
        };
        assert_eq!(member_face(&m), initial);
        for state in [ImgState::Loading, ImgState::Gone] {
            m.avatar = Some(img(1, state));
            assert_eq!(member_face(&m), initial);
        }
        m.avatar = Some(ready(1));
        assert_eq!(member_face(&m).picture, Some(path(1)));
    }

    #[test]
    fn a_games_picture_has_a_box_unless_it_has_none_to_show() {
        let shows = |state| game_picture(Some(&img(1, state)));
        assert_eq!(
            shows(ImgState::Ready(path(1))),
            Some(Shown::Picture(path(1)))
        );
        assert_eq!(shows(ImgState::Loading), Some(Shown::Waiting));
        assert_eq!(shows(ImgState::Gone), None);
        assert_eq!(game_picture(None), None);
    }

    /// Two people whose keys pick the same color by themselves show the
    /// two colors their server gave them, in the room and in the list of
    /// members.
    #[test]
    fn people_whose_keys_pick_one_color_show_their_servers_two() {
        let (lan, bob) = (fixture::member(1, 1), fixture::member(11, 1));
        assert_eq!(Color::of(&lan.id.0), Color::of(&bob.id.0));
        let bob = Member {
            color: fixture::color(2),
            ..bob
        };
        assert_ne!(member_face(&lan).color, member_face(&bob).color);
        let info = |m: &Member| howl_client::MemberInfo {
            silenced: false,
            id: m.id,
            name: m.name.clone(),
            admin: false,
            color: m.color,
            seen: 0,
        };
        let mut room = fixture::room(vec![lan.clone(), bob.clone()]);
        room.members[0].admin = true;
        let rows = scene::member_list(&[info(&lan), info(&bob)], &room);
        let colors: Vec<_> = rows.iter().map(|r| (r.id, r.color)).collect();
        assert_eq!(colors, [(lan.id, lan.color), (bob.id, bob.color)]);
    }

    #[test]
    fn this_users_face_takes_the_servers_own_avatar_over_the_global_one() {
        let me = fixture::ME;
        let mut settings = fixture::settings();
        let mut server = server();
        let initial = Face {
            picture: None,
            initial: "林".into(),
            color: Color::of(&me.0),
        };
        assert_eq!(
            my_face(Some(&settings), Some(&server), "林"),
            initial,
            "not joined yet"
        );
        server.color = Color::new(6);
        let on_server = my_face(Some(&settings), Some(&server), "林");
        assert_eq!(on_server.color, server.color.unwrap());
        assert_eq!(
            my_face(Some(&settings), None, "林"),
            initial,
            "every server's"
        );
        assert_eq!(
            my_face(None, None, "林").color,
            Color::default(),
            "no settings yet"
        );
        settings.avatar = Some(ready(1));
        fn picture(s: &Settings, server: Option<&Server>) -> Option<PathBuf> {
            my_face(Some(s), server, "林").picture
        }
        assert_eq!(picture(&settings, Some(&server)), Some(path(1)));
        server.avatar = Some(ready(2));
        assert_eq!(picture(&settings, Some(&server)), Some(path(2)));
        assert_eq!(picture(&settings, None), Some(path(1)));
    }

    /// A message shows its author's face: this user's own avatar for this
    /// server, another's as the room lists them, else the initial on the
    /// color the message keeps.
    #[test]
    fn a_message_shows_its_authors_face() {
        let settings = Settings {
            avatar: Some(ready(1)),
            ..fixture::settings()
        };
        let bob = Member {
            name: "Bob".into(),
            avatar: Some(ready(3)),
            ..fixture::member(2, 1)
        };
        let mut server = server();
        server.avatar = Some(ready(2));
        server.room = Some(fixture::room(vec![bob]));
        let said = |author: u8, name: &str| Message {
            name: name.into(),
            ..fixture::message(0, author)
        };
        let face = |m: &Message| author_face(m, Some(&settings), Some(&server));
        assert_eq!(
            face(&said(1, "林")).picture,
            Some(path(2)),
            "this server's own"
        );
        let earlier = Message {
            color: fixture::color(5),
            ..said(2, "Bob")
        };
        let bobs = (face(&said(2, "Bob")), face(&earlier));
        assert_eq!(
            (bobs.0.picture, bobs.1.color),
            (Some(path(3)), fixture::color(2))
        );
        let gone = face(&said(9, "Cy"));
        let initial = Face {
            picture: None,
            initial: "C".into(),
            color: fixture::color(9),
        };
        assert_eq!(gone, initial);
    }

    #[test]
    fn servers_and_channels_without_an_icon_take_a_color_of_their_own() {
        let channel = |name: &str, icon| Channel {
            id: howl_client::ChannelId(1),
            name: name.into(),
            icon,
            quality: howl_client::VoiceQuality::Standard,
            unread: false,
        };
        let lobby = channel_face(&channel("大厅", None));
        assert_eq!(lobby.initial, "大", "a place's name has no familiar prefix");
        let colors: std::collections::HashSet<_> = ["大厅", "游戏", "音乐", "闲聊", "a", "b"]
            .map(|name| channel_face(&channel(name, None)).color)
            .into();
        assert!(colors.len() > 1, "the name picks the color");
        let side = channel_face(&channel("游戏", Some(ready(3))));
        assert_eq!(side.picture, Some(path(3)));

        let mut server = server();
        let initial = Face {
            picture: None,
            initial: "H".into(),
            color: Color::of(&[2; 32]),
        };
        assert_eq!(server_face(&server), initial);
        server.room = Some(howl_client::Room {
            version: howl_client::VERSION,
            icon: Some(ready(4)),
            ..fixture::room(Vec::new())
        });
        assert_eq!(server_face(&server).picture, Some(path(4)));
    }

    #[test]
    fn a_picture_waits_in_a_box_of_its_shape_and_says_when_it_expired() {
        use ImgState::{Gone, Loading};
        let waiting = picture(2048, 1365, Loading, Loading);
        assert_eq!(thumbnail(&waiting), Shown::Waiting);
        assert_eq!(opened(&waiting), Shown::Waiting);
        let thumb = ImgState::Ready(path(1));
        let shown = picture(2048, 1365, thumb.clone(), Loading);
        let t = Shown::Picture(path(1));
        assert_eq!((thumbnail(&shown), opened(&shown)), (t.clone(), t));
        let whole = picture(2048, 1365, thumb.clone(), ImgState::Ready(path(2)));
        assert_eq!(opened(&whole), Shown::Picture(path(2)), "not the thumbnail");
        let gone = picture(2048, 1365, thumb, Gone);
        assert_eq!(opened(&gone), Shown::Expired, "not the thumbnail");
        assert_eq!(thumbnail(&picture(1, 1, Gone, Gone)), Shown::Expired);
    }

    /// The full picture's state decides the press, not the thumbnail's.
    #[test]
    fn a_picture_opens_while_its_full_one_may_be_there() {
        use ImgState::{Gone, Loading};
        assert!(
            opens(&picture(1, 1, Gone, Loading)),
            "only the thumbnail went"
        );
        assert!(opens(&picture(1, 1, ImgState::Ready(path(1)), Loading)));
        assert!(!opens(&picture(1, 1, ImgState::Ready(path(1)), Gone)));
    }

    #[test]
    fn a_picture_box_keeps_the_shape_within_the_tokens() {
        use ImgState::Loading;
        let size = |w, h| picture_box(&picture(w, h, Loading, Loading));
        assert_eq!(size(2048, 1365), (240.0, 160.0));
        assert_eq!(size(1365, 2048), (160.0, 240.0));
        assert_eq!(size(100, 80), (100.0, 80.0), "never above its pixels");
        assert_eq!(size(2048, 100), (240.0, theme::PICTURE_MIN), "cropped");
        assert_eq!(size(10, 10), (theme::PICTURE_MIN, theme::PICTURE_MIN));
    }
}
