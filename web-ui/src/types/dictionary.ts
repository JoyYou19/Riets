export interface DatabaseDictionary{//from TOML
    default: boolean,
    // roman?:{
    //     enabled:boolean,
    //     min_value:number,
    //     max_value:number,
    //     min_len:number,
    //     arabic_to_roman:boolean,
    //     denylist:string[],
    // },
    // acronyms:{
    //     groups:Record<string,string>,
    // },
    // formulas:{
    //     groups:Record<string,string>,
    // },
    synonyms:{
        groups:string[][],
    },
    one_way:{
        groups:string[][],
    }
}