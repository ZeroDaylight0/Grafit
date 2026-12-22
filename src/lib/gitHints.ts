import { i18n } from "$lib/i18n/index.svelte";

/**
 * The Rust core adds plain-language hints to the git errors people hit most often
 * (`git/sync.rs`, `explain`). They are written in English; this shows them in the
 * interface language. Git's own output after the hint stays as it is.
 */
const ru: Record<string, string> = {
  "The remote has commits you do not have yet. Pull first, then push again.":
    "На сервере есть коммиты, которых у вас ещё нет. Сначала сделайте Pull, потом снова Push.",
  "Your branch and the remote both have new commits. Pull with merge or rebase.":
    "И у вас, и на сервере есть новые коммиты. Сделайте Pull со слиянием (merge) или перебазированием (rebase).",
  "Sign-in failed. Add an account for this server in Settings → Accounts, or check the token's permissions.":
    "Не удалось войти. Добавьте аккаунт для этого сервера в Настройки → Аккаунты или проверьте права токена.",
  "The server could not be reached. Check your internet connection or proxy.":
    "Сервер недоступен. Проверьте подключение к интернету или прокси.",
  "You have local changes in the same files. Commit or stash them first.":
    "В этих же файлах есть локальные изменения. Сначала закоммитьте их или уберите в stash.",
  "Another git process is using this repository, or one crashed and left a lock. Wait a moment, or remove .git/index.lock with Git Doctor.":
    "Репозиторий занят другим процессом git, или он завершился с ошибкой и оставил блокировку. Подождите немного или удалите .git/index.lock через Git Doctor.",
  "The local and remote branches have no common history. Check that the remote is the right repository.":
    "У локальной и удалённой веток нет общей истории. Проверьте, что remote указывает на нужный репозиторий.",
  "This repository has no remote yet. Publish it or add a remote first.":
    "У репозитория ещё нет remote. Опубликуйте его или добавьте remote.",
  "This branch is not published yet, so there is nothing to pull. Push it first.":
    "Ветка ещё не опубликована, подтягивать нечего. Сначала сделайте Push.",
  "Some of these files still have conflicts. Resolve them first.":
    "В некоторых из этих файлов ещё есть конфликты. Сначала разрешите их.",
  "A merge or another operation is not finished yet. Continue or abort it first.":
    "Слияние или другая операция ещё не завершена. Сначала продолжите её или отмените.",
  "This file is not UTF-8 text, so editing parts of it here would damage it. Work with the whole file instead.":
    "Файл не в кодировке UTF-8, поэтому правка его частей здесь повредит его. Работайте с файлом целиком.",
  "Git is not installed": "Git не установлен",
  "Commit message is empty": "Сообщение коммита пустое",
  "No files selected for the commit": "Для коммита не выбрано ни одного файла",
};

/** Translates a known hint at the start of an error message. */
export function localizeGitError(text: string): string {
  if (i18n.locale !== "ru") return text;
  for (const [en, local] of Object.entries(ru)) {
    if (text.startsWith(en)) return local + text.slice(en.length);
  }
  return text;
}
