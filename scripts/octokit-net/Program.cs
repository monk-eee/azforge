using Octokit;

var endpoint = new Uri(args.Single());
if (endpoint.Scheme != "http" || endpoint.Host != "127.0.0.1") return 2;
var client = new GitHubClient(new ProductHeaderValue("azforge-proof"), endpoint)
{
    Credentials = new Credentials(Console.In.ReadToEnd())
};
const string owner = "OcTo", repo = "dOcS";
var commits = client.Repository.Commit;
var tip = await commits.Get(owner, repo, "preview");
var readme = await client.Repository.Content.GetAllContentsByRef(owner, repo, "README.md", "preview");
var diff = await commits.Compare(owner, repo, "main", "preview");
var history = await commits.GetAll(owner, repo, new CommitRequest {
    Sha = "preview", Author = "fixture@example.invalid",
    Since = DateTimeOffset.FromUnixTimeSeconds(1699999999),
    Until = DateTimeOffset.FromUnixTimeSeconds(1700000002)
}, new ApiOptions { PageSize = 1 });
return tip.Files.Single().Filename == "README.md" && readme.Single().Content == "# Preview\n"
    && diff.Commits.Single().Sha == tip.Sha && history.Count == 2
    && history[0].Sha == tip.Sha && history[1].Sha == tip.Parents.Single().Sha ? 0 : 1;
