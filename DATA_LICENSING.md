# Using and redistributing the data msingi collects

msingi's code is licensed under the [GPL-3.0](LICENSE). That licence covers the code only. **The data msingi fetches belongs to its sources**, and their terms apply whatever tool you fetch it with: the library, the CLI, the MCP server or the pipeline.

If you only read the data for your own research or analysis, you are unlikely to run into trouble. If you plan to **republish** it, for example in a dataset, an API, an app or a model's training data, check each source's terms below first.

This is a summary of what we found when preparing our own dataset ([#34](https://github.com/mwananchi-tech/msingi/issues/34)). It is not legal advice, and sources change their terms. Check the current terms yourself, and ask the source when in doubt.

| Source | What it is | What we found | What to do |
|---|---|---|---|
| Parliament of Kenya ([parliament.go.ke](https://www.parliament.go.ke)) | Hansard PDFs and the transcripts in them, Hansard repositories, committees | Kenya's [Copyright Act](https://kenyalaw.org/akn/ke/act/2001/12/eng@2022-12-31) excludes only written laws and court decisions from copyright, and section 25 gives the Government copyright in works made for it. So the Hansard may technically be Parliament's. It is widely republished, by mzalendo and the press. | Credit Parliament as the source. For large or commercial reuse, ask the Clerk's office for written permission. |
| [mzalendo.com](https://mzalendo.com) | Member lists and profiles, the bill tracker, speakers' profile links, its copies of the Hansard | No content licence is published on the site. | Ask Mzalendo before republishing their member and bill data. Don't republish member photos. |
| [kenyalaw.org](https://kenyalaw.org) | The bill listing | Kenya Law's [Creative Commons page](http://www.kenyalaw.org/kl/index.php?id=2161) says legal text is public domain and its database and metadata are CC BY-SA 4.0. Newer documents on the site say CC BY-NC-SA 4.0. | Linking is safe. Republishing their metadata may carry share-alike or non-commercial terms into your work. |
| YouTube | Parliament's live streams and their captions | YouTube's [Terms of Service](https://www.youtube.com/terms) forbid downloading or redistributing content without permission. | Link to the videos. Don't redistribute captions, audio or video. |
| News outlets' RSS feeds | Headlines and summaries | The outlets' copyright. | Link to the articles. Don't republish their text. |
| LLM providers | AI summaries made by the enrichment step | Generally yours, under each provider's terms. Some providers restrict using outputs to train competing models. | Say which fields are AI-generated, and by which model. Check the provider's terms before using them as training data. |

**Personal data.** Members speaking in Parliament are public officials acting in public. The Hansard also names private people, such as petitioners and people mentioned in debate. If you republish, give a contact for correction and takedown requests, as Kenya's Data Protection Act 2019 expects.
